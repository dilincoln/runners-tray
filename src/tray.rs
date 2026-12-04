//! StatusNotifierItem tray icon (what KDE Plasma and most Linux panels speak), via ksni.

use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, ToolTip, Tray};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrayEvent {
    Toggle,
    Start,
    Stop,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Mood {
    #[default]
    Stopped,
    Idle,
    Busy,
    Error,
}

pub struct RunnersTray {
    pub tx: async_channel::Sender<TrayEvent>,
    pub mood: Mood,
    pub running: bool,
    pub summary: String,
}

impl Tray for RunnersTray {
    fn id(&self) -> String {
        "runners-tray".into()
    }

    fn title(&self) -> String {
        "Runners".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.try_send(TrayEvent::Toggle);
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        [22, 32, 48].into_iter().map(|size| draw_icon(size, self.mood)).collect()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Org runners".into(),
            description: self.summary.clone(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let send = |ev: TrayEvent| move |t: &mut Self| {
            let _ = t.tx.try_send(ev);
        };
        vec![
            StandardItem {
                label: "Open".into(),
                activate: Box::new(send(TrayEvent::Toggle)),
                ..Default::default()
            }
            .into(),
            if self.running {
                StandardItem {
                    label: "Stop runners".into(),
                    icon_name: "media-playback-stop".into(),
                    activate: Box::new(send(TrayEvent::Stop)),
                    ..Default::default()
                }
            } else {
                StandardItem {
                    label: "Start runners".into(),
                    icon_name: "media-playback-start".into(),
                    activate: Box::new(send(TrayEvent::Start)),
                    ..Default::default()
                }
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(send(TrayEvent::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// A two-unit server glyph in the state colour, anti-aliased with a signed distance field.
fn draw_icon(size: i32, mood: Mood) -> Icon {
    let (r, g, b) = match mood {
        Mood::Stopped => (0x8A, 0x93, 0x9B),
        Mood::Idle => (0x5E, 0xE3, 0xA1),
        Mood::Busy => (0xF3, 0xB5, 0x4A),
        Mood::Error => (0xF2, 0x71, 0x6B),
    };
    let s = size as f32;
    let stroke = (s / 12.0).max(1.6);
    let pad = s * 0.12;
    let gap = s * 0.08;
    let unit_h = (s - 2.0 * pad - gap) / 2.0;
    let radius = s * 0.12;
    let units = [(pad, pad + unit_h), (pad + unit_h + gap, s - pad)];

    // Signed distance to a rounded rectangle.
    let rrect = |px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        let cx = (x0 + x1) / 2.0;
        let cy = (y0 + y1) / 2.0;
        let hx = (x1 - x0) / 2.0 - r;
        let hy = (y1 - y0) / 2.0 - r;
        let dx = (px - cx).abs() - hx;
        let dy = (py - cy).abs() - hy;
        let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
        outside + dx.max(dy).min(0.0) - r
    };

    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut cover: f32 = 0.0;
            for (y0, y1) in units {
                // Outline of the unit.
                let d = rrect(px, py, pad, y0, s - pad, y1, radius).abs() - stroke / 2.0;
                cover = cover.max((0.5 - d).clamp(0.0, 1.0));
                // Status LED: a filled dot on the left of the unit.
                let (lx, ly) = (pad + unit_h * 0.5, (y0 + y1) / 2.0);
                let dl = ((px - lx).powi(2) + (py - ly).powi(2)).sqrt() - stroke * 0.85;
                cover = cover.max((0.5 - dl).clamp(0.0, 1.0));
            }
            let a = (cover * 255.0).round() as u8;
            data.extend_from_slice(&[a, r, g, b]); // ARGB32, network byte order
        }
    }
    Icon { width: size, height: size, data }
}
