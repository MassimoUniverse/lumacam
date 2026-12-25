//! TLS 1.2 с общим ключом (ECDHE-PSK-AES128-CBC-SHA) — только сторона клиента.
//!
//! Нужен для одного короткого разговора: сопряжения с Camo по QR-коду. Ключ лежит в самом
//! QR-коде, сертификатов в этом режиме нет, поэтому ни Windows (Schannel), ни rustls его не умеют.
//! Весь остальной обмен с телефоном идёт через обычный TLS 1.3 (rustls).

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256, X25519};
use ring::digest::{digest, SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use std::io::{Read, Write};

const SUITE: u16 = 0xC035; // TLS_ECDHE_PSK_WITH_AES_128_CBC_SHA
const CCS: u8 = 20;
const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const DATA: u8 = 23;
const MAC: usize = 20;

type Enc = cbc::Encryptor<aes::Aes128>;
type Dec = cbc::Decryptor<aes::Aes128>;

fn bad(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("TLS: {what}"))
}

/// PRF из TLS 1.2 на SHA-256.
fn prf(secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let seed = [label.as_bytes(), seed].concat();
    let mut a = hmac::sign(&key, &seed);
    let mut out = Vec::with_capacity(len + 32);
    while out.len() < len {
        out.extend_from_slice(hmac::sign(&key, &[a.as_ref(), &seed].concat()).as_ref());
        a = hmac::sign(&key, a.as_ref());
    }
    out.truncate(len);
    out
}

struct Half {
    mac: hmac::Key,
    key: [u8; 16],
    seq: u64,
}

impl Half {
    fn tag(&mut self, kind: u8, data: &[u8]) -> hmac::Tag {
        let mut m = Vec::with_capacity(13 + data.len());
        m.extend_from_slice(&self.seq.to_be_bytes());
        m.extend_from_slice(&[kind, 3, 3]);
        m.extend_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(data);
        self.seq += 1;
        hmac::sign(&self.mac, &m)
    }

    fn seal(&mut self, kind: u8, data: &[u8], rng: &SystemRandom) -> std::io::Result<Vec<u8>> {
        let mut body = data.to_vec();
        body.extend_from_slice(self.tag(kind, data).as_ref());
        let pad = 15 - body.len() % 16;
        body.extend(std::iter::repeat_n(pad as u8, pad + 1));
        let mut iv = [0u8; 16];
        rng.fill(&mut iv).map_err(|_| bad("нет случайных чисел"))?;
        let n = body.len();
        let enc = Enc::new(&self.key.into(), &iv.into()).encrypt_padded_mut::<NoPadding>(&mut body, n).map_err(|_| bad("шифрование"))?;
        Ok([&iv, enc].concat())
    }

    fn open(&mut self, kind: u8, data: &[u8]) -> std::io::Result<Vec<u8>> {
        if data.len() < 48 || data.len() % 16 != 0 {
            return Err(bad("длина записи"));
        }
        let iv: [u8; 16] = data[..16].try_into().unwrap();
        let mut body = data[16..].to_vec();
        Dec::new(&self.key.into(), &iv.into()).decrypt_padded_mut::<NoPadding>(&mut body).map_err(|_| bad("расшифровка"))?;
        let pad = *body.last().unwrap() as usize;
        let ok_pad = pad + 1 + MAC <= body.len() && body[body.len() - pad - 1..].iter().all(|b| *b as usize == pad);
        // при плохом добивании всё равно считаем подпись, чтобы обе ошибки выглядели одинаково
        let cut = body.len() - MAC - if ok_pad { pad + 1 } else { 0 };
        let tag = body[cut..cut + MAC].to_vec();
        body.truncate(cut);
        let want = self.tag(kind, &body);
        let same = want.as_ref().iter().zip(&tag).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0;
        if !(ok_pad && same) {
            return Err(bad("запись повреждена или ключ не тот"));
        }
        Ok(body)
    }
}

pub struct PskStream<S: Read + Write> {
    sock: S,
    rng: SystemRandom,
    tx: Option<Half>,
    rx: Option<Half>,
    /// принятые, но ещё не разобранные байты рукопожатия
    hs: Vec<u8>,
    log: Vec<u8>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> std::io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad("короткое сообщение"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> std::io::Result<usize> {
        Ok(self.take(1)?[0] as usize)
    }
    fn u16(&mut self) -> std::io::Result<usize> {
        let b = self.take(2)?;
        Ok((b[0] as usize) << 8 | b[1] as usize)
    }
}

fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![kind];
    m.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    m.extend_from_slice(body);
    m
}

fn vec16(v: &[u8]) -> Vec<u8> {
    [&(v.len() as u16).to_be_bytes()[..], v].concat()
}

impl<S: Read + Write> PskStream<S> {
    pub fn connect(sock: S, identity: &[u8], psk: &[u8]) -> std::io::Result<Self> {
        let mut s = Self { sock, rng: SystemRandom::new(), tx: None, rx: None, hs: Vec::new(), log: Vec::new() };
        s.handshake(identity, psk)?;
        Ok(s)
    }

    fn record(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
        let mut h = [0u8; 5];
        self.sock.read_exact(&mut h)?;
        let len = u16::from_be_bytes([h[3], h[4]]) as usize;
        if h[1] != 3 || len > 18 * 1024 {
            return Err(bad("это не TLS"));
        }
        let mut body = vec![0u8; len];
        self.sock.read_exact(&mut body)?;
        if let Some(rx) = self.rx.as_mut() {
            body = rx.open(h[0], &body)?;
        }
        if h[0] == ALERT {
            return Err(match body.get(1) {
                Some(0) => std::io::ErrorKind::UnexpectedEof.into(),
                Some(n) => bad(&format!("телефон отказал (код {n})")),
                None => bad("телефон отказал"),
            });
        }
        Ok((h[0], body))
    }

    fn send(&mut self, kind: u8, data: &[u8]) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(data.len() + 64);
        for part in data.chunks(16384) {
            let body = match self.tx.as_mut() {
                Some(tx) => tx.seal(kind, part, &self.rng)?,
                None => part.to_vec(),
            };
            out.extend_from_slice(&[kind, 3, 3]);
            out.extend_from_slice(&vec16(&body));
        }
        self.sock.write_all(&out)
    }

    /// Следующее сообщение рукопожатия; в журнал попадает как есть.
    fn next(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
        loop {
            if self.hs.len() >= 4 {
                let len = u32::from_be_bytes([0, self.hs[1], self.hs[2], self.hs[3]]) as usize;
                if len > 65536 {
                    return Err(bad("слишком длинное сообщение"));
                }
                if self.hs.len() >= 4 + len {
                    let m: Vec<u8> = self.hs.drain(..4 + len).collect();
                    self.log.extend_from_slice(&m);
                    return Ok((m[0], m[4..].to_vec()));
                }
            }
            match self.record()? {
                (HANDSHAKE, b) => self.hs.extend_from_slice(&b),
                (k, _) => return Err(bad(&format!("неожиданная запись {k}"))),
            }
        }
    }

    fn say(&mut self, kind: u8, body: &[u8]) -> std::io::Result<()> {
        let m = message(kind, body);
        self.log.extend_from_slice(&m);
        self.send(HANDSHAKE, &m)
    }

    fn handshake(&mut self, identity: &[u8], psk: &[u8]) -> std::io::Result<()> {
        // ---- ClientHello
        let mut random = [0u8; 32];
        self.rng.fill(&mut random).map_err(|_| bad("нет случайных чисел"))?;
        let mut ch = vec![3, 3];
        ch.extend_from_slice(&random);
        ch.push(0); // без возобновления
        ch.extend_from_slice(&vec16(&[&SUITE.to_be_bytes()[..], &[0x00, 0xFF]].concat()));
        ch.extend_from_slice(&[1, 0]); // без сжатия
        let mut ext = Vec::new();
        for (id, body) in [
            (10u16, vec16(&[0, 29, 0, 23])), // кривые: x25519, P-256
            (11, vec![1, 0]),                // точки без сжатия
            (23, vec![]),                    // extended master secret
        ] {
            ext.extend_from_slice(&id.to_be_bytes());
            ext.extend_from_slice(&vec16(&body));
        }
        ch.extend_from_slice(&vec16(&ext));
        self.say(1, &ch)?;

        // ---- ServerHello
        let (kind, body) = self.next()?;
        let mut r = Reader(&body);
        if kind != 2 || r.u16()? != 0x0303 {
            return Err(bad("телефон ответил другой версией"));
        }
        let server_random = r.take(32)?.to_vec();
        let n = r.u8()?;
        r.take(n)?;
        if r.u16()? != SUITE as usize || r.u8()? != 0 {
            return Err(bad("телефон выбрал другой шифр"));
        }
        let mut ems = false;
        if !r.0.is_empty() {
            let n = r.u16()?;
            let mut e = Reader(r.take(n)?);
            while !e.0.is_empty() {
                let id = e.u16()?;
                let n = e.u16()?;
                e.take(n)?;
                ems |= id == 23;
            }
        }

        // ---- ServerKeyExchange, ServerHelloDone
        let (kind, body) = self.next()?;
        if kind != 12 {
            return Err(bad("нет ключа телефона"));
        }
        let mut r = Reader(&body);
        let n = r.u16()?;
        r.take(n)?; // подсказка о ключе
        if r.u8()? != 3 {
            return Err(bad("неизвестная кривая"));
        }
        let alg = match r.u16()? {
            29 => &X25519,
            23 => &ECDH_P256,
            _ => return Err(bad("неизвестная кривая")),
        };
        let n = r.u8()?;
        let peer = r.take(n)?.to_vec();
        if self.next()?.0 != 14 {
            return Err(bad("рукопожатие нарушено"));
        }

        // ---- ClientKeyExchange и ключи
        let mine = EphemeralPrivateKey::generate(alg, &self.rng).map_err(|_| bad("ключ"))?;
        let public = mine.compute_public_key().map_err(|_| bad("ключ"))?;
        let mut cke = vec16(identity);
        cke.push(public.as_ref().len() as u8);
        cke.extend_from_slice(public.as_ref());
        let pre = agree_ephemeral(mine, &UnparsedPublicKey::new(alg, &peer), |z| [vec16(z), vec16(psk)].concat()).map_err(|_| bad("ключ телефона"))?;
        self.say(16, &cke)?;
        let master = if ems {
            prf(&pre, "extended master secret", digest(&SHA256, &self.log).as_ref(), 48)
        } else {
            prf(&pre, "master secret", &[&random[..], &server_random].concat(), 48)
        };
        let kb = prf(&master, "key expansion", &[&server_random[..], &random].concat(), 2 * MAC + 32);
        let half = |mac: usize, key: usize| Half {
            mac: hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &kb[mac..mac + MAC]),
            key: kb[key..key + 16].try_into().unwrap(),
            seq: 0,
        };
        let (tx, rx) = (half(0, 2 * MAC), half(MAC, 2 * MAC + 16));

        // ---- переход на шифр и проверка с обеих сторон
        self.send(CCS, &[1])?;
        self.tx = Some(tx);
        let verify = prf(&master, "client finished", digest(&SHA256, &self.log).as_ref(), 12);
        self.say(20, &verify)?;
        loop {
            match self.record()? {
                (CCS, _) => break,
                // необязательный билет для возобновления: идёт до смены шифра и входит в проверку
                (HANDSHAKE, b) if b.first() == Some(&4) => self.log.extend_from_slice(&b),
                _ => return Err(bad("рукопожатие нарушено")),
            }
        }
        self.rx = Some(rx);
        let want = prf(&master, "server finished", digest(&SHA256, &self.log).as_ref(), 12);
        let (kind, got) = self.next()?;
        if kind != 20 || got != want {
            return Err(bad("телефон не подтвердил ключ"));
        }
        Ok(())
    }

    /// Следующая порция данных.
    pub fn recv(&mut self) -> std::io::Result<Vec<u8>> {
        loop {
            match self.record()? {
                (DATA, b) if b.is_empty() => {}
                (DATA, b) => return Ok(b),
                (k, _) => return Err(bad(&format!("неожиданная запись {k}"))),
            }
        }
    }

    pub fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.send(DATA, data)
    }

    /// Вежливо закрыть (close_notify).
    pub fn close(mut self) {
        let _ = self.send(ALERT, &[1, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prf_vector() {
        // общеизвестный вектор P_SHA256 для TLS 1.2
        let h = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<_>>();
        let out = prf(&h("9bbe436ba940f017b17652849a71db35"), "test label", &h("a0ba9f936cda311827a6f796ffd5198c"), 32);
        assert_eq!(out, h("e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a"));
    }

    fn half() -> Half {
        Half { mac: hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, b"key"), key: [7; 16], seq: 0 }
    }

    #[test]
    fn records_round_trip_and_reject_changes() {
        let (mut a, mut b) = (half(), half());
        let rng = SystemRandom::new();
        for n in [0usize, 1, 11, 12, 100, 16384] {
            let data = vec![n as u8; n];
            let sealed = a.seal(DATA, &data, &rng).unwrap();
            assert_eq!(b.open(DATA, &sealed).unwrap(), data);
        }
        let mut sealed = a.seal(DATA, b"hello", &rng).unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        assert!(b.open(DATA, &sealed).is_err());
        assert!(b.open(DATA, &[0; 16]).is_err());
    }
}
