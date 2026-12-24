//! Подключение к iPhone по USB-кабелю: туннель через службу usbmuxd.
//!
//! На Windows это «Apple Mobile Device Service» (ставится вместе с iTunes или приложением
//! «Устройства Apple»), слушает 127.0.0.1:27015. Просим у неё соединение с портом DroidCam
//! на телефоне — и дальше работаем с ним как с обычным сетевым.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub const USBMUXD: ([u8; 4], u16) = ([127, 0, 0, 1], 27015);

fn request(fields: &str) -> Vec<u8> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>{fields}<key>ClientVersionString</key><string>lumacam</string><key>ProgName</key><string>lumacam</string><key>kLibUSBMuxVersion</key><integer>3</integer></dict></plist>\n"
    );
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&(16 + body.len() as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // версия протокола
    out.extend_from_slice(&8u32.to_le_bytes()); // сообщение в виде plist
    out.extend_from_slice(&1u32.to_le_bytes()); // метка
    out.extend_from_slice(body.as_bytes());
    out
}

fn reply(sock: &mut TcpStream) -> Result<String, String> {
    let mut head = [0u8; 16];
    sock.read_exact(&mut head).map_err(|_| "служба Apple закрыла соединение".to_string())?;
    let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if !(16..=4 * 1024 * 1024).contains(&len) {
        return Err("непонятный ответ службы Apple".into());
    }
    let mut body = vec![0u8; len - 16];
    sock.read_exact(&mut body).map_err(|_| "служба Apple закрыла соединение".to_string())?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Значение, идущее сразу за `<key>имя</key>`: содержимое следующего тега.
fn value<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let at = xml.find(&format!("<key>{key}</key>"))? + key.len() + 11;
    let rest = &xml[at..];
    let open = rest.find('<')?;
    let close = rest[open..].find('>')? + open;
    let tag = &rest[open + 1..close];
    let end = rest[close..].find(&format!("</{tag}>"))? + close;
    Some(rest[close + 1..end].trim())
}

fn open(addr: SocketAddr, timeout: Duration) -> Result<TcpStream, String> {
    let sock = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(2))).map_err(|_| {
        "Служба Apple Mobile Device не отвечает. Установите iTunes или «Устройства Apple» из Microsoft Store — без неё Windows не видит iPhone по кабелю.".to_string()
    })?;
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    Ok(sock)
}

/// Подключённые по кабелю устройства: (номер, серийный номер).
pub fn devices_at(addr: SocketAddr, timeout: Duration) -> Result<Vec<(u32, String)>, String> {
    let mut sock = open(addr, timeout)?;
    sock.write_all(&request("<key>MessageType</key><string>ListDevices</string>")).map_err(|e| e.to_string())?;
    let xml = reply(&mut sock)?;
    let mut out: Vec<(u32, String)> = Vec::new();
    for part in xml.split("<key>Properties</key>").skip(1) {
        if value(part, "ConnectionType").unwrap_or("USB") != "USB" {
            continue; // телефон, видимый службе по Wi-Fi, нам не нужен
        }
        let Some(id) = value(part, "DeviceID").and_then(|v| v.parse::<u32>().ok()) else { continue };
        if !out.iter().any(|d| d.0 == id) {
            out.push((id, value(part, "SerialNumber").unwrap_or("").to_string()));
        }
    }
    Ok(out)
}

pub fn devices(timeout: Duration) -> Result<Vec<(u32, String)>, String> {
    devices_at(USBMUXD.into(), timeout)
}

/// Открыть туннель к `port` на телефоне. Возвращает обычное соединение.
pub fn connect_at(addr: SocketAddr, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let list = devices_at(addr, timeout)?;
    let Some((id, _)) = list.first() else {
        return Err("iPhone по USB не найден. Подключите кабель, разблокируйте телефон и нажмите «Доверять этому компьютеру».".into());
    };
    let mut sock = open(addr, timeout)?;
    let swapped = port.swap_bytes(); // служба ждёт порт в сетевом порядке байт
    let msg = format!(
        "<key>MessageType</key><string>Connect</string><key>DeviceID</key><integer>{id}</integer><key>PortNumber</key><integer>{swapped}</integer>"
    );
    sock.write_all(&request(&msg)).map_err(|e| e.to_string())?;
    let xml = reply(&mut sock)?;
    match value(&xml, "Number").and_then(|v| v.parse::<i32>().ok()) {
        Some(0) => Ok(sock),
        Some(2) => Err("USB: телефон отключился. Проверьте кабель.".into()),
        Some(3) => Err("USB: DroidCam на телефоне не запущен. Откройте приложение.".into()),
        Some(n) => Err(format!("USB-подключение отклонено (код {n})")),
        None => Err("USB: непонятный ответ службы Apple".into()),
    }
}

pub fn connect(port: u16, timeout: Duration) -> Result<TcpStream, String> {
    connect_at(USBMUXD.into(), port, timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const LIST: &str = "<plist version=\"1.0\"><dict><key>DeviceList</key><array>\
        <dict><key>DeviceID</key><integer>7</integer><key>MessageType</key><string>Attached</string>\
        <key>Properties</key><dict><key>ConnectionType</key><string>Network</string><key>DeviceID</key><integer>7</integer><key>SerialNumber</key><string>NET</string></dict></dict>\
        <dict><key>DeviceID</key><integer>12</integer><key>MessageType</key><string>Attached</string>\
        <key>Properties</key><dict><key>ConnectionSpeed</key><integer>480000000</integer><key>ConnectionType</key><string>USB</string>\
        <key>DeviceID</key><integer>12</integer><key>SerialNumber</key><string>00008110-ABCDEF</string></dict></dict>\
        </array></dict></plist>";

    fn frame(body: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(16 + body.len() as u32).to_le_bytes());
        v.extend_from_slice(&[1, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0]);
        v.extend_from_slice(body.as_bytes());
        v
    }

    /// Поддельная служба Apple: отвечает списком устройств, затем «соединено» и дальше — эхо.
    fn fake_service(result: i32) -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for conn in l.incoming().take(2) {
                let mut c = conn.unwrap();
                let mut head = [0u8; 16];
                c.read_exact(&mut head).unwrap();
                let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
                let mut body = vec![0u8; len - 16];
                c.read_exact(&mut body).unwrap();
                let text = String::from_utf8_lossy(&body).into_owned();
                if text.contains("ListDevices") {
                    c.write_all(&frame(LIST)).unwrap();
                } else {
                    // порт 4747 = 0x128B → в запросе 0x8B12 = 35602, устройство — то, что на кабеле
                    assert!(text.contains("<integer>35602</integer>") && text.contains("<key>DeviceID</key><integer>12</integer>"), "{text}");
                    c.write_all(&frame(&format!("<plist><dict><key>MessageType</key><string>Result</string><key>Number</key><integer>{result}</integer></dict></plist>"))).unwrap();
                    let mut b = [0u8; 4];
                    if c.read_exact(&mut b).is_ok() {
                        c.write_all(&b).unwrap();
                    }
                }
            }
        });
        addr
    }

    #[test]
    fn lists_only_cable_devices() {
        let addr = fake_service(0);
        let list = devices_at(addr, Duration::from_secs(2)).unwrap();
        assert_eq!(list, vec![(12, "00008110-ABCDEF".to_string())]);
    }

    #[test]
    fn opens_tunnel() {
        let addr = fake_service(0);
        let mut s = connect_at(addr, 4747, Duration::from_secs(2)).unwrap();
        s.write_all(b"ping").unwrap();
        let mut b = [0u8; 4];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
    }

    #[test]
    fn explains_refusal() {
        let addr = fake_service(3);
        let e = connect_at(addr, 4747, Duration::from_secs(2)).unwrap_err();
        assert!(e.contains("DroidCam"), "{e}");
        let dead: SocketAddr = ([127, 0, 0, 1], 9).into();
        assert!(connect_at(dead, 4747, Duration::from_millis(300)).unwrap_err().contains("Apple Mobile Device"));
    }
}
