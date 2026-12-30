//! How the window looks: colors, frosted glass, icons, common widgets.
use crate::local::{Kind, Shell};
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Shape, Stroke, StrokeKind, pos2, vec2};
use eframe::egui_glow::{CallbackFn, ShaderVersion};
use eframe::glow::{self, HasContext as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const fn white(a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(a, a, a, a)
}

const fn black(a: u8) -> Color32 {
    Color32::from_black_alpha(a)
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Colors of the whole window, one set for each of `view::THEMES`.
pub struct Palette {
    pub light: bool,
    pub accent: Color32,
    pub on_accent: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub danger: Color32,
    pub ok: Color32,
    pub busy: Color32,
    pub glass: Color32,
    pub edge: Color32,
    strong_edge: Color32,
    pub card: Color32,
    pub hover: Color32,
    /// The empty part of gauges.
    pub track: Color32,
    /// Behind typed text.
    field: Color32,
    pub select: Color32,
    pub menu: Color32,
    /// The darkest part of the backdrop.
    base: [u8; 3],
    /// Tint of dialogs, laid over what is blurred behind them.
    tint: Color32,
    /// Soft lights of the backdrop, in the corners.
    lights: [[f32; 3]; 4],
}

const DARK: Palette = Palette {
    light: false,
    accent: hex(0x8ab4ff), on_accent: hex(0x0d1830), text: hex(0xe8ecf4), muted: hex(0xabb5c8),
    danger: hex(0xff8f98), ok: hex(0x6fdc9a), busy: hex(0xf4c96b),
    glass: white(14), edge: white(34), strong_edge: white(60), card: white(18), hover: white(36), track: white(28),
    field: black(80), select: hex(0x3d5a9c), menu: hex(0x252c45),
    base: [0x12, 0x16, 0x26], tint: hex(0x2c3454),
    lights: [[74.0, 72.0, 170.0], [20.0, 104.0, 128.0], [112.0, 52.0, 122.0], [32.0, 66.0, 140.0]],
};

static PALETTES: [Palette; crate::view::THEMES.len()] = [
    DARK,
    // Black and gray around the black terminal.
    Palette {
        menu: hex(0x262626), base: [0x10, 0x10, 0x10], tint: hex(0x303030), select: hex(0x3f4f70),
        lights: [[62.0, 62.0, 66.0], [48.0, 48.0, 52.0], [40.0, 40.0, 44.0], [30.0, 30.0, 34.0]],
        ..DARK
    },
    Palette {
        light: true,
        accent: hex(0x2f6fd6), on_accent: Color32::WHITE, text: hex(0x1f2733), muted: hex(0x525c6e),
        danger: hex(0xb3261e), ok: hex(0x17703c), busy: hex(0x8a5c00),
        glass: white(110), edge: black(34), strong_edge: black(70), card: white(120), hover: white(215), track: black(30),
        field: white(190), select: hex(0xb9d3fb), menu: hex(0xf8f9fc),
        base: [0xe9, 0xed, 0xf5], tint: hex(0xf6f8fc),
        lights: [[176.0, 184.0, 246.0], [160.0, 220.0, 232.0], [236.0, 190.0, 232.0], [176.0, 206.0, 250.0]],
    },
];

static THEME: AtomicUsize = AtomicUsize::new(0);

pub fn pal() -> &'static Palette {
    &PALETTES[THEME.load(Relaxed)]
}

pub const GAP: i8 = 10;
pub const RADIUS: u8 = 14;

/// A pane of glass on the backdrop. The backdrop is smooth already, so there
/// is nothing to blur here.
pub fn glass() -> egui::Frame {
    egui::Frame::new().fill(pal().glass).stroke(Stroke::new(1.0, pal().edge)).corner_radius(RADIUS)
}

/// The edge of a pane whose content is painted by someone else.
pub fn edge(p: &egui::Painter, rect: Rect) {
    p.rect_stroke(rect, RADIUS, Stroke::new(1.0, pal().edge), StrokeKind::Inside);
}

pub struct Look {
    backdrop: egui::TextureHandle,
    /// None when the graphics driver can't do it; dialogs are opaque then.
    blur: Option<Arc<Blur>>,
    #[cfg(windows)]
    window: Option<windows_sys::Win32::Foundation::HWND>,
}

impl Look {
    pub fn new(cc: &eframe::CreationContext<'_>, theme: usize) -> Self {
        fonts(&cc.egui_ctx);
        // Ctrl+Q belongs to the programs in the terminal.
        cc.egui_ctx.options_mut(|o| o.quit_shortcuts.clear());
        apply(&cc.egui_ctx, theme);
        Self {
            backdrop: cc.egui_ctx.load_texture("backdrop", backdrop(), egui::TextureOptions::LINEAR),
            blur: cc.gl.as_ref().and_then(|gl| Blur::new(gl)).map(Arc::new),
            #[cfg(windows)]
            window: native_window(cc),
        }
    }

    pub fn set_theme(&mut self, ctx: &egui::Context, theme: usize) {
        apply(ctx, theme);
        self.backdrop.set(backdrop(), egui::TextureOptions::LINEAR);
    }

    /// Windows 11 blurs the desktop behind the window.
    /// Older versions show it as it is.
    pub fn set_transparent(&self, _on: bool) {
        #[cfg(windows)]
        if let Some(window) = self.window {
            use windows_sys::Win32::Graphics::Dwm::*;
            let kind = if _on { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE } as u32;
            // Fails harmlessly where it isn't supported.
            unsafe { DwmSetWindowAttribute(window, DWMWA_SYSTEMBACKDROP_TYPE as u32, (&raw const kind).cast(), 4) };
        }
    }

    /// `transparency` is from 0 to 1.
    pub fn paint_backdrop(&self, ui: &egui::Ui, transparency: f32) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(self.backdrop.id(), ui.ctx().content_rect(), uv, Color32::WHITE.gamma_multiply(1.0 - transparency));
    }

    /// Shows a dialog; true when it was dismissed with Escape or a click outside.
    pub fn modal(&self, ctx: &egui::Context, id: &str, title: &str, content: impl FnOnce(&mut egui::Ui)) -> bool {
        let modal = egui::Modal::new(egui::Id::unique(id)).frame(egui::Frame::NONE).backdrop_color(black(if pal().light { 36 } else { 70 }));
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
                None => Shape::rect_filled(rect, RADIUS, pal().tint),
            };
            let line = Shape::Rect(egui::epaint::RectShape::stroke(rect, RADIUS, Stroke::new(1.0, pal().edge), StrokeKind::Inside));
            ui.painter().set(below, Shape::Vec(vec![shadow.as_shape(rect, RADIUS).into(), pane, line]));
        });
        r.should_close()
    }
}

/// A field for a password must not keep what was typed for undoing.
pub fn forget_typing(ctx: &egui::Context, field: egui::Id) {
    if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, field) {
        state.clear_undoer();
        state.store(ctx, field);
    }
}

/// Puts a dialog above another open one. A dialog that was shown before would
/// come back at its old place below.
pub fn raise(ctx: &egui::Context, id: &str) {
    ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique(id)));
    ctx.request_repaint();
}

fn apply(ctx: &egui::Context, theme: usize) {
    THEME.store(theme.min(PALETTES.len() - 1), Relaxed);
    // The menu of the title bar; also the color of the blur behind the window.
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if pal().light { egui::SystemTheme::Light } else { egui::SystemTheme::Dark }));
    style(ctx);
}

/// Soft lights on a plain base, a little noise against visible color steps.
fn backdrop() -> egui::ColorImage {
    let (w, h) = (320usize, 200usize);
    let lights = [
        ([0.02, 0.0], 0.75),
        ([1.0, 0.95], 0.8),
        ([0.85, 0.0], 0.5),
        ([0.2, 1.05], 0.5),
    ];
    let mut noise = 0x2545_f491u32;
    let pixels = (0..w * h).map(|i| {
        let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
        let mut c = pal().base.map(f32::from);
        for (([lx, ly], r), rgb) in lights.into_iter().zip(pal().lights) {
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
uniform float light;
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
    // Text has to stay readable, white over a light terminal and black over a dark one.
    float l = dot(c, vec3(0.3, 0.6, 0.1));
    if (light > 0.5) {
        c = 1.0 - (1.0 - c) * min(1.0, 0.25 / max(1.0 - l, 0.01));
    } else {
        c *= min(1.0, 0.36 / max(l, 0.01));
    }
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
            gl.uniform_1_f32(at("light").as_ref(), pal().light as u8 as f32);
            let [r, g, b, _] = pal().tint.to_normalized_gamma_f32();
            gl.uniform_4_f32(at("tint").as_ref(), r, g, b, if pal().light { 0.75 } else { 0.5 });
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
    let text = RichText::new(text).color(pal().on_accent).strong();
    egui::Button::new(text).fill(pal().accent).stroke(Stroke::new(1.0, pal().strong_edge)).min_size(vec2(120.0, 38.0))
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
pub fn hue(title: &str) -> Color32 {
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
    tile(p, rect, hue(title), strong);
    p.text(rect.center(), Align2::CENTER_CENTER, initials(title), FontId::proportional(rect.height() * 0.36), on_tile());
}

fn tile(p: &egui::Painter, rect: Rect, c: Color32, strong: bool) {
    p.rect_filled(rect, 12.0, c.gamma_multiply(if strong { 0.5 } else { 0.24 }));
    p.rect_stroke(rect, 12.0, Stroke::new(1.0, c.gamma_multiply(if strong { 1.0 } else { 0.45 })), StrokeKind::Inside);
}

fn on_tile() -> Color32 {
    if pal().light { pal().text } else { Color32::WHITE }
}

/// The same tile with a drawn picture for a shell of this computer.
pub fn shell_avatar(p: &egui::Painter, rect: Rect, shell: &Shell, strong: bool) {
    let at = |x: f32, y: f32| rect.center() + vec2(x, y) * (rect.height() / 44.0);
    let line = Stroke::new(3.0 * rect.height() / 44.0, on_tile());
    match shell.kind {
        Kind::PowerShell => {
            // The new PowerShell has a color of its own.
            tile(p, rect, if shell.program.ends_with("pwsh.exe") { hex(0x35c4c8) } else { hex(0x4f8dff) }, strong);
            p.line(vec![at(-9.0, -9.0), at(0.5, 0.0), at(-9.0, 9.0)], line);
            p.line_segment([at(2.0, 9.0), at(11.0, 9.0)], line);
        }
        Kind::Cmd => {
            tile(p, rect, hex(0x9aa4b8), strong);
            p.text(at(0.0, 0.0), Align2::CENTER_CENTER, r"C:\_", FontId::monospace(rect.height() * 0.34), on_tile());
        }
        Kind::Wsl => {
            tile(p, rect, hex(0xf2b84b), strong);
            let oval = |x, y, w, h, c| p.add(egui::epaint::EllipseShape::filled(at(x, y), vec2(w, h) * (rect.height() / 44.0), c));
            let (black, white, orange) = (hex(0x14171f), hex(0xf4f6fa), hex(0xf5a623));
            // A penguin: feet, body, head, belly, eyes, beak.
            oval(-5.5, 14.0, 5.0, 2.4, orange);
            oval(5.5, 14.0, 5.0, 2.4, orange);
            oval(0.0, 4.0, 10.5, 11.0, black);
            oval(0.0, -7.0, 7.0, 7.5, black);
            oval(0.0, 5.5, 7.0, 8.5, white);
            for x in [-2.6, 2.6] {
                oval(x, -8.5, 2.1, 2.5, white);
                oval(x * 0.8, -8.2, 0.9, 1.1, black);
            }
            oval(0.0, -4.6, 3.0, 1.7, orange);
        }
    }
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
        p.rect_filled(rect, 12.0, if active { pal().hover } else { pal().card });
    }
    if active {
        marker(p, row);
    }
    let line = Stroke::new(1.7, if active || resp.hovered() { pal().text } else { pal().muted });
    let at = |x: f32, y: f32| rect.center() + vec2(x, y);
    match icon {
        Icon::Home => {
            p.line(vec![at(-10.0, 0.0), at(0.0, -9.0), at(10.0, 0.0)], line);
            p.line(vec![at(-7.0, -2.0), at(-7.0, 9.0), at(7.0, 9.0), at(7.0, -2.0)], line);
        }
        Icon::Update => {
            let line = Stroke::new(1.9, pal().accent);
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
    p.rect_filled(r, 1.5, pal().accent);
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
    /// The switch between the terminal and the files.
    Files,
}

pub struct SessionIcon<'a> {
    pub title: &'a str,
    pub shell: Option<&'a Shell>,
    /// Tells apart several sessions on one server; 1 is not shown.
    pub number: usize,
    pub address: &'a str,
    pub state: &'a str,
    pub dot: Color32,
    pub active: bool,
    /// Whether the files are shown in place of the terminal; None if there are none.
    pub files: Option<bool>,
}

pub fn session_icon(ui: &mut egui::Ui, s: &SessionIcon<'_>) -> Clicked {
    let switch = s.files.filter(|_| s.active);
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), if switch.is_some() { 96.0 } else { 66.0 }), egui::Sense::click());
    let tile = Rect::from_center_size(pos2(row.center().x, row.top() + 24.0), vec2(44.0, 44.0));
    let toggled = switch.is_some_and(|files| terminal_or_files(ui, &resp, pos2(row.center().x, row.top() + 80.0), files));
    let x = Rect::from_center_size(tile.right_top() + vec2(-1.0, 3.0), vec2(18.0, 18.0));
    let close = ui.interact(x, resp.id.with("close"), egui::Sense::click());
    let hovered = resp.hovered() || close.hovered();
    let p = ui.painter();
    if hovered && !s.active {
        p.rect_filled(tile.expand(2.0), 14.0, pal().card);
    }
    match s.shell {
        Some(shell) => shell_avatar(p, tile, shell, s.active),
        None => avatar(p, tile, s.title, s.active),
    }
    if s.active {
        marker(p, row.with_max_y(tile.bottom() + 2.0));
    }
    let dot = tile.right_bottom() - vec2(4.0, 4.0);
    p.circle_filled(dot, 6.0, Color32::from_rgb(pal().base[0], pal().base[1], pal().base[2]));
    p.circle_filled(dot, 4.0, s.dot);
    let caption = |text: String, width: f32| {
        let color = if s.active { pal().text } else { pal().muted };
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
    p.galley(left, name, pal().text);
    if let Some(g) = number {
        p.galley(end, g, pal().text);
    }
    if hovered {
        p.circle_filled(x.center(), 9.0, if close.hovered() { pal().danger } else { Color32::from_rgb(0x46, 0x4e, 0x66) });
        cross(p, x.center(), if close.hovered() { Color32::BLACK } else { Color32::WHITE });
    }
    let result = if close.clicked() || resp.middle_clicked() {
        Clicked::Close
    } else if toggled {
        Clicked::Files
    } else if resp.clicked() {
        Clicked::Open
    } else {
        Clicked::No
    };
    if switch.is_none() || ui.rect_contains_pointer(tile) {
        beside(&resp, |ui| {
        ui.label(RichText::new(s.title).strong());
        ui.label(RichText::new(s.address).color(pal().muted));
        ui.colored_label(s.dot, s.state);
        });
    }
    result
}

/// Two halves of a small switch below the open session.
fn terminal_or_files(ui: &egui::Ui, session: &egui::Response, center: Pos2, files: bool) -> bool {
    let all = Rect::from_center_size(center, vec2(62.0, 26.0));
    let p = ui.painter();
    p.rect_filled(all, 9.0, pal().card);
    p.rect_stroke(all, 9.0, Stroke::new(1.0, pal().edge), StrokeKind::Inside);
    let mut clicked = false;
    for (i, hint) in ["Terminal", "Files (Ctrl+Shift+F)"].into_iter().enumerate() {
        let half = Rect::from_center_size(center + vec2(if i == 0 { -15.5 } else { 15.5 }, 0.0), vec2(31.0, 26.0));
        let r = ui.interact(half, session.id.with(hint), egui::Sense::click());
        let on = files == (i == 1);
        if on {
            p.rect_filled(half.shrink(2.0), 7.0, pal().accent);
        } else if r.hovered() {
            p.rect_filled(half.shrink(2.0), 7.0, pal().hover);
        }
        let line = Stroke::new(1.6, if on { pal().on_accent } else { pal().text });
        if i == 0 { prompt(p, half.center(), line) } else { folder(p, half.center(), line) }
        clicked |= r.clicked() && !on;
        beside(&r, |ui| drop(ui.label(hint)));
    }
    clicked
}

/// `>_`
pub fn prompt(p: &egui::Painter, c: Pos2, line: Stroke) {
    p.line(vec![c + vec2(-6.0, -4.0), c + vec2(-2.0, 0.0), c + vec2(-6.0, 4.0)], line);
    p.line_segment([c + vec2(0.0, 4.0), c + vec2(6.0, 4.0)], line);
}

/// The outline of a folder.
pub fn folder(p: &egui::Painter, c: Pos2, line: Stroke) {
    let at = |x: f32, y: f32| c + vec2(x, y);
    p.add(Shape::closed_line(vec![at(-6.5, -5.0), at(-2.0, -5.0), at(-0.5, -3.0), at(6.5, -3.0), at(6.5, 5.0), at(-6.5, 5.0)], line));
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
    ui.painter().rect_filled(rect, RADIUS, if hovered { pal().hover } else { pal().card });
    edge(ui.painter(), rect);
    avatar(ui.painter(), Rect::from_min_size(rect.min + vec2(11.0, 11.0), vec2(44.0, 44.0)), title, hovered);
    let p = ui.painter().with_clip_rect(rect.with_max_x(rect.right() - 160.0));
    p.text(rect.min + vec2(69.0, 13.0), Align2::LEFT_TOP, title, FontId::proportional(16.0), pal().text);
    p.text(rect.min + vec2(69.0, 37.0), Align2::LEFT_TOP, address, FontId::proportional(13.0), pal().muted);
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

/// A card of a shell, half as wide. Tells whether to open it, and whether to
/// do so with administrator rights.
pub fn shell_card(ui: &mut egui::Ui, width: f32, shell: &Shell, admin: bool) -> (bool, bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 66.0), egui::Sense::click());
    let hovered = resp.contains_pointer();
    let p = ui.painter();
    p.rect_filled(rect, RADIUS, if hovered { pal().hover } else { pal().card });
    edge(p, rect);
    shell_avatar(p, Rect::from_min_size(rect.min + vec2(11.0, 11.0), vec2(44.0, 44.0)), shell, hovered);
    let room = width - 69.0 - if admin { 84.0 } else { 12.0 };
    let line = |text: &str, size, color, y| {
        let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), FontId::proportional(size), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room);
        p.galley(rect.min + vec2(69.0, y), p.layout_job(job), color);
    };
    line(&shell.name, 16.0, pal().text, 13.0);
    line(&shell.program.file_name().unwrap_or_default().to_string_lossy(), 13.0, pal().muted, 37.0);
    let open = resp.clicked();
    let inner = egui::UiBuilder::new().id_salt(&shell.name).max_rect(rect.shrink(14.0)).layout(egui::Layout::right_to_left(egui::Align::Center));
    let mut ui = ui.new_child(inner);
    (open, admin && ui.button("Admin").on_hover_text("With administrator rights, in a separate window").clicked())
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(if pal().light { egui::Theme::Light } else { egui::Theme::Dark });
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
        v.override_text_color = Some(pal().text);
        // Menus and tooltips.
        v.window_fill = pal().menu.gamma_multiply(0.96);
        v.window_stroke = Stroke::new(1.0, pal().edge);
        v.menu_corner_radius = CornerRadius::same(12);
        v.popup_shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(90) };
        // Blinking would redraw the window for nothing.
        v.text_cursor.blink = false;
        v.extreme_bg_color = pal().field;
        v.selection.bg_fill = pal().select;
        v.selection.stroke = Stroke::new(1.0, pal().accent);
        for (w, fill, edge) in [
            (&mut v.widgets.inactive, pal().card, pal().edge),
            (&mut v.widgets.hovered, pal().hover, pal().strong_edge),
            (&mut v.widgets.active, pal().hover, pal().strong_edge),
            (&mut v.widgets.open, pal().hover, pal().strong_edge),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, edge);
            w.corner_radius = CornerRadius::same(10);
            w.expansion = 0.0;
        }
    });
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
    crate::title::take_over(window, &cc.egui_ctx);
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
    fn colors_are_readable() {
        for p in &PALETTES {
            let [r, g, b] = p.base;
            let base = Color32::from_rgb(r, g, b);
            for (what, c, bg) in [("text", p.text, base), ("muted", p.muted, base), ("danger", p.danger, base), ("ok", p.ok, base), ("busy", p.busy, base),
                ("menu", p.muted, p.menu), ("dialog", p.muted, p.tint), ("button", p.on_accent, p.accent), ("selected", p.text, p.select)] {
                let k = crate::view::contrast(c, bg);
                assert!(k >= 4.5, "{what} on {base:?}: {k}");
            }
        }
    }

    #[test]
    fn initials_are_short() {
        let all = ["web-prod", "Router", "192.168.0.227", "база данных", "x", "--"].map(initials);
        assert_eq!(all, ["WP", "RO", "227", "БД", "X", "?"]);
    }
}
