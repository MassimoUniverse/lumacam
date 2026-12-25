//! Пульт камеры телефона — полоса под картинкой, рядом с качеством и частотой кадров.

use egui::{popup, AboveOrBelow, PopupCloseBehavior, RichText, Ui};

use super::theme::*;
use super::widgets::*;
use super::{icon, App};
use crate::droidcam::{CamState, State, Status};

type Actions = Vec<(&'static str, &'static str, Option<f64>)>;

fn camera_name(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "back" => "Основная".into(),
        "front" => "Фронтальная".into(),
        "ultrawide" | "ultra wide" | "wide" => "Широкая".into(),
        "telephoto" | "tele" => "Теле".into(),
        _ => raw.to_string(),
    }
}

/// Порядок и короткие подписи объективов, как в камере телефона: 0.5×, 1×, 2×, в конце фронтальная.
fn lens_labels(names: &[String]) -> Vec<(usize, String)> {
    let split = |n: &str| {
        let (word, zoom) = n.rsplit_once(' ')?;
        Some((word.to_string(), zoom.strip_suffix('×')?.parse::<f32>().ok()?, zoom.to_string()))
    };
    let mut list: Vec<(f32, usize, String)> = names
        .iter()
        .enumerate()
        .map(|(i, n)| match split(n) {
            Some((word, z, _)) if word == "Фронтальная" => (1000.0 + z, i, word),
            Some((_, z, zoom)) => (z, i, zoom),
            None => (2000.0, i, camera_name(n)),
        })
        .collect();
    list.sort_by(|a, b| a.0.total_cmp(&b.0));
    let twice = |s: &str| list.iter().filter(|x| x.2 == s).count() > 1;
    list.iter().map(|(_, i, s)| (*i, if twice(s) { names[*i].clone() } else { s.clone() })).collect()
}

impl App {
    /// Есть ли что показывать. Не зависит от связи: при обрыве полоса гаснет, но не исчезает.
    pub(super) fn has_phone_row(&self, cam: &CamState) -> bool {
        self.s.transport != "camera" && (!cam.cameras.is_empty() || !cam.info.is_empty())
    }

    pub(super) fn phone_row(&mut self, ui: &mut Ui, st: &Status, cam: &CamState) {
        let live = st.state == State::Streaming && !cam.info.is_empty();
        let camo = self.s.transport == "camo";
        let mut actions: Actions = Vec::new();
        ui.horizontal(|ui| {
            ui.set_height(CONTROL_H);
            ui.add_enabled_ui(live, |ui| {
                if cam.cameras.len() > 1 {
                    ui.label(RichText::new("Объектив").size(13.0).color(TEXT_FAINT));
                    let labels = lens_labels(&cam.cameras);
                    let opts: Vec<Seg<usize>> = labels.iter().map(|(i, n)| Seg::new(*i, n.as_str())).collect();
                    let mut active = cam.num("active").map_or(usize::MAX, |v| v as usize);
                    if segmented(ui, &mut active, &opts, false) {
                        if let Some(id) = cam.camera_ids.get(active) {
                            self.s.camo_lens = id.clone();
                        }
                        actions.push(("", "camera", Some(active as f64)));
                    }
                }
                if camo {
                    return; // фокус и экспозицию Camo подстраивает сам
                }
                ui.add_space(if cam.cameras.len() > 1 { 10.0 } else { 0.0 });
                let id = egui::Id::new("phone-settings");
                let open = ui.memory(|m| m.is_popup_open(id));
                let kind = if open { Kind::Active } else { Kind::Secondary };
                let btn = Btn::new(&format!("{}  Зум, фокус, свет", icon::SLIDERS), kind).tip("Настройки камеры самого телефона").show(ui);
                if btn.clicked() {
                    ui.memory_mut(|m| m.toggle_popup(id));
                } else if live && self.shot.as_ref().is_some_and(|s| s.update == "phone") {
                    ui.memory_mut(|m| m.open_popup(id));
                }
                if live {
                    popup::popup_above_or_below_widget(ui, id, &btn, AboveOrBelow::Above, PopupCloseBehavior::CloseOnClickOutside, |ui| {
                        ui.set_min_width(360.0);
                        ui.set_max_width(360.0);
                        ui.spacing_mut().item_spacing.y = 10.0;
                        egui::Frame::new().inner_margin(egui::Margin::same(10)).show(ui, |ui| self.phone_settings(ui, cam, &mut actions));
                    });
                }
            });
        });
        for (key, action, value) in actions {
            match value {
                Some(v) if !key.is_empty() => self.phone_set(key, action, v),
                v => {
                    self.engine.phone(action, v);
                }
            }
        }
    }

    /// Зум, экспозиция, фокус и баланс белого — то, что умеет DroidCam.
    fn phone_settings(&mut self, ui: &mut Ui, cam: &CamState, actions: &mut Actions) {
        let zoom = self.phone_value("zmValue", cam.num("zmValue").unwrap_or(1.0));
        let ev = self.phone_value("evValue", cam.num("evValue").unwrap_or(0.0));
        let mf = self.phone_value("mfValue", cam.num("mfValue").unwrap_or(0.5));
        let wb = self.phone_value("wbValue", cam.num("wbValue").unwrap_or(4500.0));
        if super::cam_has(cam, "zmValue") {
            let (lo, hi) = (cam.num("zmMin").unwrap_or(1.0), cam.num("zmMax").unwrap_or(10.0));
            if hi > lo {
                let mut v = zoom;
                if slider(ui, SliderSpec { label: "Зум телефона", min: lo, max: hi.min(10.0), step: 0.1, default: lo, help: "Оптический и цифровой зум самой камеры — качественнее, чем приближение в LumaCam" }, &mut v, |v| format!("{v:.1}×")) {
                    actions.push(("zmValue", "zoom", Some(v)));
                }
            }
        }
        if super::cam_has(cam, "evValue") {
            let (lo, hi) = (cam.num("evMin").unwrap_or(-8.0).max(-4.0), cam.num("evMax").unwrap_or(8.0).min(4.0));
            let mut v = ev.clamp(lo, hi);
            if slider(ui, SliderSpec { label: "Экспозиция телефона", min: lo, max: hi, step: 0.1, default: 0.0, help: "Яркость на стороне камеры: лучше исправлять здесь, чем вытягивать потом" }, &mut v, |v| format!("{v:+.1} EV")) {
                actions.push(("evValue", "ev", Some(v)));
            }
            let mut lock = cam.flag("aeLock");
            if toggle_row(ui, "Замок экспозиции", "Телефон перестаёт сам менять яркость", &mut lock) {
                actions.push(("", "el_toggle", None));
            }
        }
        separator(ui);
        let mode = cam.num("focusMode").unwrap_or(0.0) as i32;
        let mut m = mode;
        ui.label(RichText::new("Фокус").size(13.0).color(TEXT_DIM));
        let opts = [Seg::new(0, "По нажатию"), Seg::new(1, "Следящий"), Seg::new(2, "Ручной")];
        if segmented(ui, &mut m, &opts, true) {
            if m == 2 {
                actions.push(("mfValue", "mf", Some(mf)));
            } else {
                actions.push(("", "focus_mode", Some(m as f64)));
            }
        }
        if mode == 2 {
            let mut v = mf;
            if slider(ui, SliderSpec { label: "Дистанция фокуса", min: 0.0, max: 1.0, step: 0.01, default: 0.5, help: "0 — близко, 1 — далеко" }, &mut v, |v| format!("{:.0}%", v * 100.0)) {
                actions.push(("mfValue", "mf", Some(v)));
            }
        }
        if super::cam_has(cam, "wbValue") {
            separator(ui);
            let mut auto = cam.num("wbMode").unwrap_or(0.0) == 0.0;
            if toggle_row(ui, "Авто-баланс белого телефона", "Выключите, чтобы задать температуру вручную", &mut auto) {
                if auto {
                    actions.push(("", "wb_auto", None));
                } else {
                    actions.push(("wbValue", "wb_k", Some(wb)));
                }
            }
            if !auto {
                let (lo, hi) = (cam.num("wbMin").unwrap_or(2000.0), cam.num("wbMax").unwrap_or(8000.0));
                let mut v = wb.clamp(lo, hi);
                if slider(ui, SliderSpec { label: "Температура", min: lo, max: hi, step: 50.0, default: 4500.0f64.clamp(lo, hi), help: "" }, &mut v, |v| format!("{v:.0} K")) {
                    actions.push(("wbValue", "wb_k", Some(v)));
                }
            }
            let mut lock = cam.flag("wbLock");
            if toggle_row(ui, "Замок баланса белого", "", &mut lock) {
                actions.push(("", "wb_lock", None));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::lens_labels;

    fn labels(names: &[&str]) -> Vec<(usize, String)> {
        lens_labels(&names.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn lenses_go_from_wide_to_tele() {
        let l = labels(&["Теле 5×", "Основная 2×", "Основная 1×", "Фронтальная 1×", "Широкая 0.9×", "Широкая 0.5×"]);
        let l: Vec<(usize, &str)> = l.iter().map(|(i, s)| (*i, s.as_str())).collect();
        assert_eq!(l, [(5, "0.5×"), (4, "0.9×"), (2, "1×"), (1, "2×"), (0, "5×"), (3, "Фронтальная")]);
        // одинаковое увеличение у двух камер — показываем полные имена
        assert_eq!(labels(&["Основная 2×", "Теле 2×"]), [(0, "Основная 2×".to_string()), (1, "Теле 2×".to_string())]);
        // DroidCam присылает только слова, порядок его
        assert_eq!(labels(&["Front", "Back"]), [(0, "Фронтальная".to_string()), (1, "Основная".to_string())]);
    }
}
