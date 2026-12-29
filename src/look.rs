//! How the window looks: colors, frosted glass, icons, common widgets.
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Shape, Stroke, StrokeKind, pos2, vec2};
use eframe::egui_glow::{CallbackFn, ShaderVersion};
use eframe::glow::{self, HasContext as _};
use std::sync::Arc;

const fn white(a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(a, a, a, a)
}

pub const ACCENT: Color32 = Color32::from_rgb(0x8a, 0xb4, 0xff);
pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xec, 0xf4);
pub const MUTED: Color32 = Color32::from_rgb(0xab, 0xb5, 0xc8);
pub const DANGER: Color32 = Color32::from_rgb(0xff, 0x8f, 0x98);
pub const OK: Color32 = Color32::from_rgb(0x6f, 0xdc, 0x9a);
pub const BUSY: Color32 = Color32::from_rgb(0xf4, 0xc9, 0x6b);
const GLASS: Color32 = white(14);
const EDGE: Color32 = white(34);
const CARD: Color32 = white(18);
const HOVER: Color32 = white(36);
/// The title bar and the darkest part of the backdrop.
const BASE: [u8; 3] = [0x12, 0x16, 0x26];
/// Tint of dialogs, laid over what is blurred behind them.
const TINT: Color32 = Color32::from_rgb(0x2c, 0x34, 0x54);
pub const GAP: i8 = 10;
pub const RADIUS: u8 = 14;

/// A pane of glass on the backdrop. The backdrop is smooth already, so there
/// is nothing to blur here.
pub fn glass() -> egui::Frame {
    egui::Frame::new().fill(GLASS).stroke(Stroke::new(1.0, EDGE)).corner_radius(RADIUS)
}

/// The edge of a pane whose content is painted by someone else.
pub fn edge(p: &egui::Painter, rect: Rect) {
    p.rect_stroke(rect, RADIUS, Stroke::new(1.0, EDGE), StrokeKind::Inside);
}

pub struct Look {
    backdrop: egui::TextureHandle,
    /// None when the graphics driver can't do it; dialogs are opaque then.
    blur: Option<Arc<Blur>>,
    #[cfg(windows)]
    window: Option<windows_sys::Win32::Foundation::HWND>,
}

impl Look {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        style(&cc.egui_ctx);
        fonts(&cc.egui_ctx);
        // The title bar; also makes the blur behind the window a dark one.
        cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
        Self {
            backdrop: cc.egui_ctx.load_texture("backdrop", backdrop(), egui::TextureOptions::LINEAR),
            blur: cc.gl.as_ref().and_then(|gl| Blur::new(gl)).map(Arc::new),
            #[cfg(windows)]
            window: native_window(cc),
        }
    }

    /// Windows 11 blurs the desktop behind the window, also under the title bar.
    /// Older versions show it as it is.
    pub fn set_transparent(&self, _on: bool) {
        #[cfg(windows)]
        if let Some(window) = self.window {
            use windows_sys::Win32::Graphics::Dwm::*;
            let solid = u32::from_le_bytes([BASE[0], BASE[1], BASE[2], 0]);
            let kind = if _on { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE } as u32;
            let caption = if _on { DWMWA_COLOR_DEFAULT } else { solid };
            for (what, value) in [(DWMWA_SYSTEMBACKDROP_TYPE, kind), (DWMWA_CAPTION_COLOR, caption)] {
                // Fails harmlessly where it isn't supported.
                unsafe { DwmSetWindowAttribute(window, what as u32, (&raw const value).cast(), 4) };
            }
        }
    }

    /// `transparency` is from 0 to 1.
    pub fn paint_backdrop(&self, ui: &egui::Ui, transparency: f32) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(self.backdrop.id(), ui.ctx().content_rect(), uv, Color32::WHITE.gamma_multiply(1.0 - transparency));
    }

    /// Shows a dialog; true when it was dismissed with Escape or a click outside.
    pub fn modal(&self, ctx: &egui::Context, id: &str, title: &str, content: impl FnOnce(&mut egui::Ui)) -> bool {
        let modal = egui::Modal::new(egui::Id::unique(id)).frame(egui::Frame::NONE).backdrop_color(Color32::from_black_alpha(70));
        let r = modal.show(ctx, |ui| {
            // The glass goes below the content, but its size is known only after.
            let below = ui.painter().add(Shape::Noop);
            let frame = egui::Frame::new().inner_margin(24).show(ui, |ui| {
                ui.label(RichText::new(title).size(20.0).strong());
                ui.add_space(12.0);
                content(ui);
            });
            let rect = frame.response.rect;
            let shadow = egui::Shadow { offset: [0, 10], blur: 36, spread: 0, color: Color32::from_black_alpha(80) };
            let pane = match &self.blur {
                Some(b) => b.shape(rect),
                None => Shape::rect_filled(rect, RADIUS, TINT),
            };
            let line = Shape::Rect(egui::epaint::RectShape::stroke(rect, RADIUS, Stroke::new(1.0, EDGE), StrokeKind::Inside));
            ui.painter().set(below, Shape::Vec(vec![shadow.as_shape(rect, RADIUS).into(), pane, line]));
        });
        r.should_close()
    }
}

/// Soft lights on a dark base, a little noise against visible color steps.
fn backdrop() -> egui::ColorImage {
    let (w, h) = (320usize, 200usize);
    let lights = [
        ([0.02, 0.0], 0.75, [74.0, 72.0, 170.0]),
        ([1.0, 0.95], 0.8, [20.0, 104.0, 128.0]),
        ([0.85, 0.0], 0.5, [112.0, 52.0, 122.0]),
        ([0.2, 1.05], 0.5, [32.0, 66.0, 140.0]),
    ];
    let mut noise = 0x2545_f491u32;
    let pixels = (0..w * h).map(|i| {
        let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
        let mut c = BASE.map(f32::from);
        for ([lx, ly], r, rgb) in lights {
            let d = ((x - lx).powi(2) + (y - ly).powi(2)).sqrt() / r;
            let k = (1.0 - d).clamp(0.0, 1.0);
            let k = k * k * (3.0 - 2.0 * k) * 0.55;
            for (c, l) in c.iter_mut().zip(rgb) {
                *c += (l - *c) * k;
            }
        }
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        let n = (noise >> 24) as f32 / 255.0;
        let [r, g, b] = c.map(|v| (v + n) as u8);
        Color32::from_rgb(r, g, b)
    });
    egui::ColorImage::new([w, h], pixels.collect())
}

/// Blurs what is already painted under a dialog.
struct Blur {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
}

const VERTEX: &str = "
IN vec2 pos;
void main() { gl_Position = vec4(pos, 0.0, 1.0); }";

/// The smaller copies of the texture (bias) do most of the blurring, the
/// weighted sum hides their pixels.
const FRAGMENT: &str = "
uniform sampler2D behind;
uniform vec4 area;
uniform vec4 pane;
uniform float radius;
uniform vec4 tint;
void main() {
    vec2 uv = (gl_FragCoord.xy - area.xy) / area.zw;
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int y = -3; y <= 3; y++) {
        for (int x = -3; x <= 3; x++) {
            vec2 d = vec2(float(x), float(y));
            float w = exp(-dot(d, d) / 5.0);
            sum += w * TEXTURE(behind, uv + d * 7.0 / area.zw, 3.0).rgb;
            total += w;
        }
    }
    vec2 q = abs(gl_FragCoord.xy - pane.xy - pane.zw * 0.5) - pane.zw * 0.5 + radius;
    float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float a = clamp(0.5 - dist, 0.0, 1.0);
    vec3 c = sum / total;
    // White text has to stay readable over a light terminal.
    c *= min(1.0, 0.36 / max(dot(c, vec3(0.3, 0.6, 0.1)), 0.01));
    COLOR = vec4(mix(c, tint.rgb, tint.a) * a, a);
}";

impl Blur {
    fn new(gl: &glow::Context) -> Option<Self> {
        let version = ShaderVersion::get(gl);
        let precision = if version.is_embedded() { "precision highp float;" } else { "" };
        let (vertex, fragment) = if version.is_new_shader_interface() {
            ("#define IN in", "#define TEXTURE texture\n#define COLOR color\nout vec4 color;")
        } else {
            ("#define IN attribute", "#define TEXTURE texture2D\n#define COLOR gl_FragColor")
        };
        unsafe {
            let program = gl.create_program().ok()?;
            for (kind, defs, body) in [(glow::VERTEX_SHADER, vertex, VERTEX), (glow::FRAGMENT_SHADER, fragment, FRAGMENT)] {
                let s = gl.create_shader(kind).ok()?;
                gl.shader_source(s, &format!("{}\n{precision}\n{defs}\n{body}", version.version_declaration()));
                gl.compile_shader(s);
                gl.attach_shader(program, s);
                gl.delete_shader(s);
            }
            gl.bind_attrib_location(program, 0, "pos");
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                eprintln!("No blur: {}", gl.get_program_info_log(program));
                gl.delete_program(program);
                return None;
            }
            let (vao, vbo) = (gl.create_vertex_array().ok()?, gl.create_buffer().ok()?);
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let corners = [-1f32, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0].map(f32::to_ne_bytes);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, corners.as_flattened(), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            Some(Self { program, vao, vbo })
        }
    }

    fn shape(self: &Arc<Self>, rect: Rect) -> Shape {
        let blur = self.clone();
        let paint = move |info: egui::PaintCallbackInfo, painter: &eframe::egui_glow::Painter| blur.paint(painter.gl(), &info);
        Shape::Callback(egui::PaintCallback { rect, callback: Arc::new(CallbackFn::new(paint)) })
    }

    fn paint(&self, gl: &glow::Context, info: &egui::PaintCallbackInfo) {
        let v = info.viewport_in_pixels();
        let [sw, sh] = info.screen_size_px.map(|n| n as i32);
        let (x, y) = (v.left_px.max(0), v.from_bottom_px.max(0));
        let (w, h) = ((v.left_px + v.width_px).min(sw) - x, (v.from_bottom_px + v.height_px).min(sh) - y);
        if w <= 0 || h <= 0 {
            return;
        }
        // Dialogs are repainted rarely, so the copy is not kept around.
        unsafe {
            let Ok(texture) = gl.create_texture() else { return };
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (k, v) in [
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            gl.copy_tex_image_2d(glow::TEXTURE_2D, 0, glow::RGB, x, y, w, h, 0);
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.use_program(Some(self.program));
            let at = |name| gl.get_uniform_location(self.program, name);
            gl.uniform_1_i32(at("behind").as_ref(), 0);
            gl.uniform_4_f32(at("area").as_ref(), x as f32, y as f32, w as f32, h as f32);
            gl.uniform_4_f32(at("pane").as_ref(), v.left_px as f32, v.from_bottom_px as f32, v.width_px as f32, v.height_px as f32);
            gl.uniform_1_f32(at("radius").as_ref(), RADIUS as f32 * info.pixels_per_point);
            let [r, g, b, _] = TINT.to_normalized_gamma_f32();
            gl.uniform_4_f32(at("tint").as_ref(), r, g, b, 0.5);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
            gl.delete_texture(texture);
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
        }
    }
}

impl Look {
    pub fn destroy(&self, gl: Option<&glow::Context>) {
        if let (Some(b), Some(gl)) = (&self.blur, gl) {
            b.destroy(gl);
        }
    }
}

pub fn primary(text: &str) -> egui::Button<'_> {
    let text = RichText::new(text).color(Color32::from_rgb(0x0d, 0x18, 0x30)).strong();
    egui::Button::new(text).fill(ACCENT).stroke(Stroke::new(1.0, white(60))).min_size(vec2(120.0, 38.0))
}

pub fn secondary(text: &str) -> egui::Button<'_> {
    egui::Button::new(text).min_size(vec2(100.0, 38.0))
}

/// Up to three characters that stand for a server on its icon.
fn initials(title: &str) -> String {
    if let Ok(ip) = title.parse::<std::net::Ipv4Addr>() {
        return ip.octets()[3].to_string();
    }
    let mut words = title.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let (a, b) = (words.next().unwrap_or("?"), words.next());
    let s: String = match b {
        Some(b) => a.chars().take(1).chain(b.chars().take(1)).collect(),
        None => a.chars().take(2).collect(),
    };
    s.to_uppercase()
}

/// The same server always gets the same color.
fn hue(title: &str) -> Color32 {
    const HUES: [[u8; 3]; 7] = [
        [0x7c, 0x9c, 0xff], [0x4f, 0xc3, 0xd9], [0x62, 0xcf, 0x9b], [0xe8, 0xb4, 0x5e],
        [0xf0, 0x8a, 0x78], [0xe5, 0x7f, 0xb4], [0xaf, 0x8c, 0xf5],
    ];
    let n = title.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    let [r, g, b] = HUES[n as usize % HUES.len()];
    Color32::from_rgb(r, g, b)
}

/// A colored glass tile with the initials of a server.
pub fn avatar(p: &egui::Painter, rect: Rect, title: &str, strong: bool) {
    let c = hue(title);
    p.rect_filled(rect, 12.0, c.gamma_multiply(if strong { 0.5 } else { 0.24 }));
    p.rect_stroke(rect, 12.0, Stroke::new(1.0, c.gamma_multiply(if strong { 1.0 } else { 0.45 })), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, initials(title), FontId::proportional(rect.height() * 0.36), Color32::WHITE);
}

#[derive(Clone, Copy)]
pub enum Icon {
    Home,
    Sliders,
    Update,
}

/// A square button of the side bar. Icons are drawn, so they need no font.
pub fn icon_button(ui: &mut egui::Ui, icon: Icon, active: bool, hint: &str) -> bool {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), egui::Sense::click());
    let rect = Rect::from_center_size(row.center(), vec2(46.0, 46.0));
    let p = ui.painter();
    if active || resp.hovered() {
        p.rect_filled(rect, 12.0, if active { HOVER } else { CARD });
    }
    if active {
        marker(p, row);
    }
    let line = Stroke::new(1.7, if active || resp.hovered() { TEXT } else { MUTED });
    let at = |x: f32, y: f32| rect.center() + vec2(x, y);
    match icon {
        Icon::Home => {
            p.line(vec![at(-10.0, 0.0), at(0.0, -9.0), at(10.0, 0.0)], line);
            p.line(vec![at(-7.0, -2.0), at(-7.0, 9.0), at(7.0, 9.0), at(7.0, -2.0)], line);
        }
        Icon::Update => {
            let line = Stroke::new(1.9, ACCENT);
            p.line_segment([at(0.0, -9.0), at(0.0, 4.0)], line);
            p.line(vec![at(-5.0, -1.0), at(0.0, 4.0), at(5.0, -1.0)], line);
            p.line(vec![at(-9.0, 5.0), at(-9.0, 9.0), at(9.0, 9.0), at(9.0, 5.0)], line);
        }
        Icon::Sliders => {
            for (y, knob) in [(-7.0, 4.0), (0.0, -4.0), (7.0, 2.0)] {
                p.line_segment([at(-10.0, y), at(knob - 3.0, y)], line);
                p.line_segment([at(knob + 3.0, y), at(10.0, y)], line);
                p.circle_stroke(at(knob, y), 2.7, line);
            }
        }
    }
    let clicked = resp.clicked();
    beside(&resp, |ui| drop(ui.label(hint)));
    clicked
}

/// Marks the open page at the left edge of the side bar.
fn marker(p: &egui::Painter, row: Rect) {
    let r = Rect::from_center_size(pos2(row.left() + 1.5, row.center().y), vec2(3.0, 22.0));
    p.rect_filled(r, 1.5, ACCENT);
}

/// A tooltip to the right, so that it doesn't cover the icons below.
pub fn beside(resp: &egui::Response, content: impl FnOnce(&mut egui::Ui)) {
    let mut tip = egui::Tooltip::for_enabled(resp);
    tip.popup = tip.popup.align(egui::RectAlign::RIGHT);
    tip.gap(8.0).show(content);
}

#[derive(PartialEq)]
pub enum Clicked {
    No,
    Open,
    Close,
}

pub struct SessionIcon<'a> {
    pub title: &'a str,
    /// Tells apart several sessions on one server; 1 is not shown.
    pub number: usize,
    pub address: &'a str,
    pub state: &'a str,
    pub dot: Color32,
    pub active: bool,
}

pub fn session_icon(ui: &mut egui::Ui, s: &SessionIcon<'_>) -> Clicked {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), egui::Sense::click());
    let tile = Rect::from_center_size(pos2(row.center().x, row.top() + 24.0), vec2(44.0, 44.0));
    let x = Rect::from_center_size(tile.right_top() + vec2(-1.0, 3.0), vec2(18.0, 18.0));
    let close = ui.interact(x, resp.id.with("close"), egui::Sense::click());
    let hovered = resp.hovered() || close.hovered();
    let p = ui.painter();
    if hovered && !s.active {
        p.rect_filled(tile.expand(2.0), 14.0, CARD);
    }
    avatar(p, tile, s.title, s.active);
    if s.active {
        marker(p, row.with_max_y(tile.bottom() + 2.0));
    }
    let dot = tile.right_bottom() - vec2(4.0, 4.0);
    p.circle_filled(dot, 6.0, Color32::from_rgb(BASE[0], BASE[1], BASE[2]));
    p.circle_filled(dot, 4.0, s.dot);
    let caption = |text: String, width: f32| {
        let color = if s.active { TEXT } else { MUTED };
        let mut job = egui::text::LayoutJob::simple_singleline(text, FontId::proportional(11.0), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        p.layout_job(job)
    };
    // The number has to stay visible when the name is cut.
    let number = (s.number > 1).then(|| caption(format!(" {}", s.number), 30.0));
    let extra = number.as_ref().map_or(0.0, |g| g.size().x);
    let name = caption(s.title.to_owned(), row.width() - extra - 4.0);
    let left = pos2(row.center().x - (name.size().x + extra) / 2.0, tile.bottom() + 4.0);
    let end = left + vec2(name.size().x, 0.0);
    p.galley(left, name, TEXT);
    if let Some(g) = number {
        p.galley(end, g, TEXT);
    }
    if hovered {
        p.circle_filled(x.center(), 9.0, if close.hovered() { DANGER } else { Color32::from_rgb(0x46, 0x4e, 0x66) });
        cross(p, x.center(), if close.hovered() { Color32::BLACK } else { Color32::WHITE });
    }
    let result = if close.clicked() || resp.middle_clicked() {
        Clicked::Close
    } else if resp.clicked() {
        Clicked::Open
    } else {
        Clicked::No
    };
    beside(&resp, |ui| {
        ui.label(RichText::new(s.title).strong());
        ui.label(RichText::new(s.address).color(MUTED));
        ui.colored_label(s.dot, s.state);
    });
    result
}

fn cross(p: &egui::Painter, c: Pos2, color: Color32) {
    for d in [vec2(3.0, 3.0), vec2(3.0, -3.0)] {
        p.line_segment([c - d, c + d], Stroke::new(1.4, color));
    }
}

pub enum Card {
    Connect,
    Edit,
    Delete,
}

pub fn card(ui: &mut egui::Ui, i: usize, title: &str, address: &str) -> Option<Card> {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), egui::Sense::click());
    let hovered = resp.contains_pointer();
    ui.painter().rect_filled(rect, RADIUS, if hovered { HOVER } else { CARD });
    edge(ui.painter(), rect);
    avatar(ui.painter(), Rect::from_min_size(rect.min + vec2(11.0, 11.0), vec2(44.0, 44.0)), title, hovered);
    let p = ui.painter().with_clip_rect(rect.with_max_x(rect.right() - 160.0));
    p.text(rect.min + vec2(69.0, 13.0), Align2::LEFT_TOP, title, FontId::proportional(16.0), TEXT);
    p.text(rect.min + vec2(69.0, 37.0), Align2::LEFT_TOP, address, FontId::proportional(13.0), MUTED);
    let mut action = resp.clicked().then_some(Card::Connect);
    let inner = egui::UiBuilder::new().id_salt(i).max_rect(rect.shrink(14.0)).layout(egui::Layout::right_to_left(egui::Align::Center));
    let mut ui = ui.new_child(inner);
    if ui.button("Delete").clicked() {
        action = Some(Card::Delete);
    }
    if ui.button("Edit").clicked() {
        action = Some(Card::Edit);
    }
    action
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.menu_margin = Margin::same(8);
        s.animation_time = 0.0;
        s.interaction.tooltip_delay = 0.25;
        for (_, f) in s.text_styles.iter_mut() {
            if f.size == 12.5 || f.size == 13.0 {
                f.size = 14.0;
            }
        }
        let v = &mut s.visuals;
        v.override_text_color = Some(TEXT);
        // Menus and tooltips.
        v.window_fill = Color32::from_rgba_unmultiplied(0x25, 0x2c, 0x45, 0xf4);
        v.window_stroke = Stroke::new(1.0, EDGE);
        v.menu_corner_radius = CornerRadius::same(12);
        v.popup_shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(90) };
        // Blinking would redraw the window for nothing.
        v.text_cursor.blink = false;
        v.extreme_bg_color = Color32::from_black_alpha(80);
        v.selection.bg_fill = Color32::from_rgb(0x3d, 0x5a, 0x9c);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        for (w, fill, edge) in [
            (&mut v.widgets.inactive, CARD, EDGE),
            (&mut v.widgets.hovered, HOVER, white(60)),
            (&mut v.widgets.active, HOVER, white(60)),
            (&mut v.widgets.open, HOVER, white(60)),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, edge);
            w.corner_radius = CornerRadius::same(10);
            w.expansion = 0.0;
        }
    });
}

/// The program icon, a glass tile with a prompt, `n` pixels wide.
pub fn icon(n: usize) -> egui::IconData {
    // Drawn in units of 1/64 of the width.
    let unit = 64.0 / n as f32;
    // Distance to a line from a to b.
    let line = |p: Pos2, a: Pos2, b: Pos2| {
        let t = ((p - a).dot(b - a) / (b - a).length_sq()).clamp(0.0, 1.0);
        p.distance(a + (b - a) * t)
    };
    let rgba = (0..n * n).flat_map(|i| {
        let p = pos2((i % n) as f32 + 0.5, (i / n) as f32 + 0.5) * unit;
        let q = (p - pos2(32.0, 32.0)).abs() - vec2(16.0, 16.0);
        let tile = ((15.5 - q.max(vec2(0.0, 0.0)).length()) / unit + 0.5).clamp(0.0, 1.0);
        let prompt = line(p, pos2(18.0, 20.0), pos2(30.0, 32.0)).min(line(p, pos2(30.0, 32.0), pos2(18.0, 44.0))).min(line(p, pos2(34.0, 45.0), pos2(47.0, 45.0)));
        let ink = ((3.2 - prompt) / unit + 0.5).clamp(0.0, 1.0);
        let k = (p.x + p.y) / 128.0;
        let c = Color32::from_rgb(0x5b, 0x6c, 0xf0).lerp_to_gamma(Color32::from_rgb(0x1f, 0xa3, 0xb8), k).lerp_to_gamma(Color32::WHITE, ink);
        [c.r(), c.g(), c.b(), (tile * 255.0) as u8]
    });
    egui::IconData { rgba: rgba.collect(), width: n as u32, height: n as u32 }
}

/// Gives memory that was needed only for a while back to Windows. What is
/// still in use comes back by itself on the next access.
pub fn release_memory() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(windows)]
fn native_window(cc: &eframe::CreationContext<'_>) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = cc.window_handle().ok()?.as_raw() else { return None };
    let window = h.hwnd.get() as _;
    crate::dpi::follow_windows(window);
    Some(window)
}

/// System fonts look native and keep the program small.
fn fonts(ctx: &egui::Context) {
    let find = |names: &[&str]| {
        let dir = if cfg!(windows) {
            std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts")
        } else {
            "/usr/share/fonts/truetype/dejavu".into()
        };
        names.iter().find_map(|n| std::fs::read(dir.join(n)).ok())
    };
    let mut f = egui::FontDefinitions::default();
    for (family, names) in [
        (egui::FontFamily::Monospace, &["CascadiaMono.ttf", "consola.ttf", "DejaVuSansMono.ttf"][..]),
        (egui::FontFamily::Proportional, &["segoeui.ttf", "DejaVuSans.ttf"][..]),
    ] {
        if let Some(bytes) = find(names) {
            let name = format!("system-{family}");
            f.font_data.insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
            f.families.get_mut(&family).unwrap().insert(0, name);
        }
    }
    ctx.set_fonts(f);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_are_short() {
        let all = ["web-prod", "Router", "192.168.0.227", "база данных", "x", "--"].map(initials);
        assert_eq!(all, ["WP", "RO", "227", "БД", "X", "?"]);
    }
}
