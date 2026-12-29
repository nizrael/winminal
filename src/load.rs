//! The strip below the terminal that shows the load of the server.
use crate::look::{ACCENT, BUSY, DANGER, MUTED, TEXT};
use crate::stats::{Stats, share};
use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, pos2, vec2};

/// `stats` are None until the first report.
pub fn bar(ui: &mut egui::Ui, stats: Option<&Stats>) {
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        let empty = Stats::default();
        let s = stats.unwrap_or(&empty);
        let cpu = s.cpu.first().copied();
        item(ui, "CPU", cpu, &cpu.map_or("…".into(), percent), |ui| cpu_details(ui, s));
        if !s.gpus.is_empty() {
            let max = s.gpus.iter().map(|g| g.load).fold(0.0, f32::max);
            item(ui, "GPU", Some(max), &percent(max), |ui| gpu_details(ui, s));
        }
        let used = s.total - s.available;
        let ram = stats.map(|_| share(used, s.total));
        let text = if ram.is_some() { format!("{} / {}", size(used), size(s.total)) } else { "…".into() };
        item(ui, "RAM", ram, &text, |ui| memory_details(ui, s));
        // Small service partitions are only in the details.
        for d in s.disks.iter().filter(|d| d.mount == "/" || d.total > 2 << 20).take(4) {
            let name: String = if d.mount.chars().count() > 14 { "…".chars().chain(d.mount.chars().skip(d.mount.chars().count() - 13)).collect() } else { d.mount.clone() };
            if !item(ui, &name, Some(d.share()), &format!("{} free", size(d.free)), |ui| disk_details(ui, s)) {
                break;
            }
        }
    });
}

fn color(share: f32) -> Color32 {
    match share {
        0.9.. => DANGER,
        0.75.. => BUSY,
        _ => ACCENT,
    }
}

fn gauge(p: &egui::Painter, rect: Rect, share: f32) {
    p.rect_filled(rect, 2.5, Color32::from_white_alpha(28));
    let fill = rect.with_max_x(rect.left() + rect.width() * share.clamp(0.0, 1.0));
    p.rect_filled(fill, 2.5, color(share));
}

/// One value with a gauge; false if there was no room for it.
fn item(ui: &mut egui::Ui, name: &str, share: Option<f32>, text: &str, details: impl FnOnce(&mut egui::Ui)) -> bool {
    const GAUGE: f32 = 38.0;
    let lay = |s: &str, c| ui.painter().layout_no_wrap(s.to_owned(), FontId::proportional(12.5), c);
    let (name, text) = (lay(name, MUTED), lay(text, TEXT));
    let width = name.size().x + 7.0 + GAUGE + 7.0 + text.size().x;
    if width > ui.available_width() {
        return false;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(width, ui.available_height()), egui::Sense::hover());
    let y = rect.center().y;
    let x = rect.left() + name.size().x + 7.0;
    let p = ui.painter();
    p.galley(pos2(rect.left(), y - name.size().y / 2.0), name, MUTED);
    gauge(p, Rect::from_min_max(pos2(x, y - 2.5), pos2(x + GAUGE, y + 2.5)), share.unwrap_or(0.0));
    p.galley(pos2(x + GAUGE + 7.0, y - text.size().y / 2.0), text, TEXT);
    let mut tip = egui::Tooltip::for_enabled(&resp);
    tip.popup = tip.popup.align(egui::RectAlign::TOP_START);
    tip.gap(8.0).width(420.0).show(|ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        details(ui);
    });
    true
}

/// A line of the details: a name, a gauge and a value.
fn row(ui: &mut egui::Ui, name: &str, part: Option<f32>, value: &str) {
    ui.add(egui::Label::new(RichText::new(name).color(MUTED)).wrap_mode(egui::TextWrapMode::Extend));
    let (rect, _) = ui.allocate_exact_size(vec2(if part.is_some() { 110.0 } else { 0.0 }, 14.0), egui::Sense::hover());
    if let Some(s) = part {
        gauge(ui.painter(), Rect::from_center_size(rect.center(), vec2(rect.width(), 5.0)), s);
    }
    ui.add(egui::Label::new(value).wrap_mode(egui::TextWrapMode::Extend));
    ui.end_row();
}

fn table(ui: &mut egui::Ui, title: &str, rows: impl FnOnce(&mut egui::Ui)) {
    ui.label(RichText::new(title).strong());
    egui::Grid::new(title).num_columns(3).spacing([12.0, 4.0]).show(ui, rows);
}

fn cpu_details(ui: &mut egui::Ui, s: &Stats) {
    table(ui, "Processor", |ui| {
        row(ui, "Load average", None, &s.load);
        row(ui, "Uptime", None, &uptime(s.uptime));
        row(ui, "Cores", None, &s.cpu.len().saturating_sub(1).to_string());
    });
    // One column for each core, so that any number of them fits.
    let cores = s.cpu.get(1..).unwrap_or_default();
    if cores.is_empty() {
        return;
    }
    let step = (260.0 / cores.len() as f32).clamp(2.0, 26.0);
    let (rect, _) = ui.allocate_exact_size(vec2(step * cores.len() as f32, 44.0), egui::Sense::hover());
    for (i, c) in cores.iter().enumerate() {
        let x = rect.left() + step * i as f32;
        let slot = Rect::from_min_max(pos2(x, rect.top()), pos2(x + step - if step > 6.0 { 4.0 } else { 0.5 }, rect.bottom()));
        ui.painter().rect_filled(slot, 2.0, Color32::from_white_alpha(22));
        ui.painter().rect_filled(slot.with_min_y(slot.bottom() - (slot.height() * c).max(1.0)), 2.0, color(*c));
        if step > 20.0 {
            ui.painter().text(slot.center_top() + vec2(0.0, 2.0), Align2::CENTER_TOP, format!("{:.0}", c * 100.0), FontId::proportional(9.5), TEXT);
        }
    }
}

fn gpu_details(ui: &mut egui::Ui, s: &Stats) {
    for (i, g) in s.gpus.iter().enumerate() {
        ui.push_id(i, |ui| table(ui, &g.name, |ui| {
            row(ui, "Load", Some(g.load), &percent(g.load));
            if let Some((used, total)) = g.memory {
                row(ui, "Memory", Some(share(used, total)), &format!("{} / {}", size(used), size(total)));
            }
            if let Some(t) = g.celsius {
                row(ui, "Temperature", None, &format!("{t:.0} °C"));
            }
        }));
    }
}

fn memory_details(ui: &mut egui::Ui, s: &Stats) {
    table(ui, "Memory", |ui| {
        let used = s.total - s.available;
        row(ui, "Used", Some(share(used, s.total)), &format!("{} / {}", size(used), size(s.total)));
        row(ui, "Available", None, &size(s.available));
        row(ui, "Cache", None, &size(s.cached));
        if s.swap.1 > 0 {
            row(ui, "Swap", Some(share(s.swap.0, s.swap.1)), &format!("{} / {}", size(s.swap.0), size(s.swap.1)));
        }
    });
}

fn disk_details(ui: &mut egui::Ui, s: &Stats) {
    table(ui, "Disks", |ui| {
        for d in s.disks.iter().take(16) {
            let name: String = d.mount.chars().take(40).collect();
            row(ui, &name, Some(d.share()), &format!("{} free of {}", size(d.free), size(d.total)));
        }
    });
}

fn percent(share: f32) -> String {
    format!("{:.0}%", share * 100.0)
}

/// From KB.
fn size(kb: u64) -> String {
    let mb = kb as f64 / 1024.0;
    match mb {
        ..1000.0 => format!("{mb:.0} MB"),
        ..10_240.0 => format!("{:.1} GB", mb / 1024.0),
        ..1_024_000.0 => format!("{:.0} GB", mb / 1024.0),
        _ => format!("{:.1} TB", mb / 1_048_576.0),
    }
}

fn uptime(seconds: f64) -> String {
    let m = (seconds / 60.0) as u64;
    match (m / 1440, m / 60 % 24, m % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}
