//! Canvas renderer of the map's hosts and links. With thousands of hosts,
//! one SVG element per dot, link, name and job ring made every update and
//! every zoom step re-render tens of thousands of DOM nodes; the canvas
//! draws them in a few paths instead, and only what is in view: hosts and
//! links on one canvas, redrawn only when something changes. A host with a
//! job in progress is simply drawn in the job colour: no animation, so an
//! idle map costs nothing, however many jobs run.
//! Group cards (tens of them, with buttons) and cluster outlines stay SVG,
//! on top, sharing the same view box.

use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use js_sys::wasm_bindgen::closure::Closure;
use js_sys::wasm_bindgen::{JsCast, JsValue};
use web_sys::CanvasRenderingContext2d as Ctx;

use crate::map::{DOT, Layout, Links, Rings, Tone};

/// Height of host names, in map units (a dot is `2 * DOT` wide).
const NAME_FONT: f64 = 4.0;

/// Theme colours, read from the CSS variables of `style.css`.
pub struct Palette {
    ok: String,
    bad: String,
    warn: String,
    unknown: String,
    unassigned: String,
    job: String,
    canvas: String,
    fg: String,
    muted: String,
    accent: String,
}

impl Palette {
    pub fn read() -> Self {
        let style = web_sys::window().and_then(|window| {
            let root = window.document()?.document_element()?;
            window.get_computed_style(&root).ok().flatten()
        });
        let var = |name: &str, fallback: &str| {
            style
                .as_ref()
                .and_then(|s| s.get_property_value(name).ok())
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| fallback.to_string())
        };
        Self {
            ok: var("--ok", "#4e9a74"),
            bad: var("--bad", "#c4625c"),
            warn: var("--warn", "#c39549"),
            unknown: var("--unknown", "#6d7a86"),
            unassigned: var("--unassigned", "#3d4852"),
            job: var("--job", "#7fb2d6"),
            canvas: var("--canvas", "#1a2127"),
            fg: var("--fg", "#d3dbe2"),
            muted: var("--muted", "#8796a3"),
            accent: var("--accent", "#6f9fbd"),
        }
    }

    fn tone(&self, tone: Tone) -> &str {
        match tone {
            Tone::Ok => &self.ok,
            Tone::Bad => &self.bad,
            Tone::Warn => &self.warn,
            Tone::Unknown => &self.unknown,
            Tone::Unassigned => &self.unassigned,
        }
    }
}

/// Links stop this far from a group's center, still under its card (a
/// 236 × 124 rectangle): shorter lines, not all meeting in one point.
const LINK_STOP: f64 = 58.0;

/// The point of segment `a`→`center` at `LINK_STOP` from `center`.
pub fn link_end(ax: f64, ay: f64, cx: f64, cy: f64) -> (f64, f64) {
    let (dx, dy) = (ax - cx, ay - cy);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= LINK_STOP {
        (cx, cy)
    } else {
        (cx + dx / len * LINK_STOP, cy + dy / len * LINK_STOP)
    }
}

/// The part of the map shown: center and size of the view box, in map units.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
}

impl View {
    /// Map units per CSS pixel in an element of `width` × `height` pixels,
    /// fitted like SVG's default `preserveAspectRatio` (xMidYMid meet).
    pub fn units_per_pixel(&self, width: f64, height: f64) -> f64 {
        (self.w / width.max(1.0)).max(self.h / height.max(1.0))
    }

    /// Map point under the pixel (`px`, `py`) of such an element.
    pub fn map_point(self, px: f64, py: f64, width: f64, height: f64) -> (f64, f64) {
        let k = self.units_per_pixel(width, height);
        (
            self.cx + (px - width / 2.0) * k,
            self.cy + (py - height / 2.0) * k,
        )
    }
}

/// Everything one frame shows.
pub struct Frame<'a> {
    pub layout: &'a Layout,
    /// Hosts with a job in progress, drawn in the job colour.
    pub rings: &'a Rings,
    /// Hosts whose job was only seen finished, drawn in the job colour for
    /// a moment (`pages::Flashes`).
    pub flashes: &'a crate::pages::Flashes,
    pub view: View,
    pub hovered: Option<&'a str>,
    /// D31: the assignment nodes hovered or selected (indices in the
    /// layout's groups): their ribbons stand out, with their statistics.
    pub focus: &'a [usize],
    /// Assignment nodes clicked (labels display: only their links drawn).
    pub clicked: &'a [usize],
    /// D31: how links are drawn.
    pub links: Links,
    /// D31: the ribbon under the pointer (index in the layout's bundles):
    /// its hosts' links fan out.
    pub hovered_bundle: Option<usize>,
    /// D31: ribbons opened by a click: their hosts' links stay fanned out.
    pub opened: &'a [usize],
    /// The host shown in the right panel.
    pub selected: Option<&'a str>,
    /// Hosts picked on the map (Ctrl + click, Shift + drag): indices in `layout.hosts`.
    pub picked: &'a [usize],
    /// D32: hosts the assignment being edited would select: indices in
    /// `layout.hosts`.
    pub preview: &'a [usize],
    /// Ribbons (indices in `layout.bundles`) with a job of their assignment
    /// in progress on some of their hosts: drawn in the job colour.
    pub busy_ribbons: &'a [usize],
    /// Per-host links (index in `layout.hosts`, node) with a job of that
    /// assignment in progress on that host: drawn in the job colour.
    pub busy_links: &'a std::collections::HashSet<(usize, usize)>,
    /// Draw host names (zoomed in).
    pub names: bool,
    /// D34: REPL mode: the map is frozen (one grey), with the targets and
    /// the latest command's results.
    pub repl: Option<&'a crate::repl::ReplFrame>,
    /// D38: hosts with comments: an "i" badge at their upper-right corner.
    pub noted: &'a std::collections::HashSet<String>,
    /// D45: hosts where Apply is paused: a pause badge at their upper-left
    /// corner.
    pub paused: &'a std::collections::HashSet<String>,
    /// D63: hosts whose last Apply left an attribute aside, its runbook
    /// needing a runner: a badge at their lower-left corner.
    pub needs_runner: &'a std::collections::HashSet<String>,
}

fn dash(pattern: &[f64]) -> JsValue {
    pattern
        .iter()
        .map(|v| JsValue::from_f64(*v))
        .collect::<js_sys::Array>()
        .into()
}

/// (cluster, node) of the ribbons opened by a click: their hosts' own links
/// are drawn instead (hovering a ribbon only highlights it).
fn fanned(f: &Frame) -> Vec<(usize, usize)> {
    f.layout
        .bundles
        .iter()
        .enumerate()
        .filter(|(i, _)| f.opened.contains(i))
        .map(|(_, b)| (b.cluster, b.node))
        .collect()
}

/// Whether `bundle` is drawn as a ribbon: grouped links (per host: only
/// zoomed far out or folded), unless its hosts' own links fan out.
fn ribbon_drawn(
    f: &Frame,
    bundle: &crate::map::Bundle,
    tiny: bool,
    fanned: &[(usize, usize)],
) -> bool {
    let folded = f.layout.folded(bundle.cluster);
    if f.links == Links::PerHost && !(tiny || folded) {
        return false;
    }
    folded || !fanned.contains(&(bundle.cluster, bundle.node))
}

/// Pixels between two chevrons of the flow, and their speed (pixels per
/// second): light and slow.
const FLOW_SPACING: f64 = 56.0;
const FLOW_SPEED: f64 = 16.0;

/// D31: the flow along the ribbons, on its own canvas over the hosts' one
/// (redrawn ~30 times a second, the hosts' canvas only when something
/// changes): faint chevrons sliding from each assignment towards the hosts
/// it constrains ("the assignment spreads the truth to its hosts"), `now`
/// in milliseconds. Nothing when zoomed far out.
pub fn draw_flow(
    ctx: &Ctx,
    width: f64,
    height: f64,
    dpr: f64,
    palette: &Palette,
    f: &Frame,
    now: f64,
) {
    let vp = Viewport::setup(ctx, width, height, dpr, f.view);
    let tiny = DOT * vp.k < 3.0;
    // D34: nothing flows while the map is frozen
    if !f.layout.links || tiny || f.repl.is_some() {
        return;
    }
    let fanned = fanned(f);
    let focus = !f.focus.is_empty() || f.hovered_bundle.is_some();
    let phase = (now / 1000.0 * FLOW_SPEED) % FLOW_SPACING;
    // a job in progress along a ribbon (a run, a schedule firing): faster
    let busy_phase = (now / 1000.0 * FLOW_SPEED * 2.5) % FLOW_SPACING;
    ctx.set_line_cap("round");
    ctx.set_line_join("round");
    ctx.set_line_width(1.4 / vp.k);
    for (i, bundle) in f.layout.bundles.iter().enumerate() {
        if !ribbon_drawn(f, bundle, tiny, &fanned) {
            continue;
        }
        let Some(((cx, cy), (ex, ey))) = f.layout.bundle_ends(bundle) else {
            continue;
        };
        if !vp.segment_seen(cx, cy, ex, ey) {
            continue;
        }
        let total: usize = bundle.tones.iter().sum();
        if total == 0 {
            continue;
        }
        let strong =
            f.focus.contains(&bundle.node) || f.hovered_bundle == Some(i) || f.opened.contains(&i);
        let busy = f.busy_ribbons.contains(&i);
        let alpha = match (strong || busy, focus) {
            (true, _) => 0.45,
            (false, false) => 0.22,
            (false, true) => 0.07,
        };
        ctx.set_stroke_style_str(if busy { &palette.job } else { &palette.fg });
        let pixels = crate::map::ribbon_pixels(total);
        // from the card to the arrowhead's base, in pixels along the ribbon
        let (ux, uy, len) = unit(ex, ey, cx, cy);
        let head = (pixels * 1.1 + 7.0) / vp.k;
        let length = (len - head) * vp.k;
        if length < FLOW_SPACING {
            continue;
        }
        let (half, depth) = ((pixels * 0.45 + 2.5) / vp.k, (pixels * 0.35 + 3.0) / vp.k);
        let mut at = if busy { busy_phase } else { phase };
        while at < length {
            // fade in after the card, out before the arrowhead
            let edge = at.min(length - at);
            let a = alpha * (edge / 18.0).clamp(0.0, 1.0);
            if a > 0.005 {
                let (px, py) = (ex + ux * at / vp.k, ey + uy * at / vp.k);
                ctx.set_global_alpha(a);
                ctx.begin_path();
                ctx.move_to(px - ux * depth - uy * half, py - uy * depth + ux * half);
                ctx.line_to(px, py);
                ctx.line_to(px - ux * depth + uy * half, py - uy * depth - ux * half);
                ctx.stroke();
            }
            at += FLOW_SPACING;
        }
    }
    ctx.set_global_alpha(1.0);
    ctx.set_line_join("miter");
    ctx.set_line_cap("butt");
}

/// The unit vector from (`x0`, `y0`) to (`x1`, `y1`), and the length.
fn unit(x0: f64, y0: f64, x1: f64, y1: f64) -> (f64, f64, f64) {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-9 {
        (0.0, 0.0, 0.0)
    } else {
        (dx / len, dy / len, len)
    }
}

/// Adds an arrowhead to the current path: its tip at `tip`, pointing
/// along `u` (a unit vector), `length` long and `half` wide on each side.
fn arrow_head(ctx: &Ctx, tip: (f64, f64), u: (f64, f64), length: f64, half: f64) {
    let (bx, by) = (tip.0 - u.0 * length, tip.1 - u.1 * length);
    ctx.move_to(tip.0, tip.1);
    ctx.line_to(bx - u.1 * half, by + u.0 * half);
    ctx.line_to(bx + u.1 * half, by - u.0 * half);
    ctx.close_path();
}

fn circle(ctx: &Ctx, x: f64, y: f64, r: f64) {
    ctx.move_to(x + r, y);
    let _ = ctx.arc(x, y, r, 0.0, TAU);
}

/// An agent-based host's mark (D28): a diamond about as large as a dot.
fn diamond(ctx: &Ctx, x: f64, y: f64, r: f64) {
    let d = r * 1.3;
    ctx.move_to(x, y - d);
    ctx.line_to(x + d, y);
    ctx.line_to(x, y + d);
    ctx.line_to(x - d, y);
    ctx.close_path();
}

/// A canvas set up for drawing in map units, and the part of the map in view.
#[derive(Clone, Copy)]
struct Viewport {
    /// CSS pixels per map unit.
    k: f64,
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
}

impl Viewport {
    /// Clear `ctx` (`width` × `height` CSS pixels, backing store scaled by
    /// `dpr`) and set its transform to map units.
    fn setup(ctx: &Ctx, width: f64, height: f64, dpr: f64, view: View) -> Self {
        let _ = ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        ctx.clear_rect(0.0, 0.0, width * dpr, height * dpr);
        let k = 1.0 / view.units_per_pixel(width, height);
        let _ = ctx.set_transform(
            k * dpr,
            0.0,
            0.0,
            k * dpr,
            dpr * (width / 2.0 - view.cx * k),
            dpr * (height / 2.0 - view.cy * k),
        );
        // room for rings and names
        let margin = DOT + 30.0;
        Self {
            k,
            x0: view.cx - width / 2.0 / k - margin,
            x1: view.cx + width / 2.0 / k + margin,
            y0: view.cy - height / 2.0 / k - margin,
            y1: view.cy + height / 2.0 / k + margin,
        }
    }

    fn seen(&self, x: f64, y: f64) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    fn segment_seen(&self, ax: f64, ay: f64, bx: f64, by: f64) -> bool {
        ax.max(bx) >= self.x0
            && ax.min(bx) <= self.x1
            && ay.max(by) >= self.y0
            && ay.min(by) <= self.y1
    }

    /// A line width in map units, never thinner than one pixel (sub-pixel
    /// lines cost twice as much to draw).
    fn line(&self, w: f64) -> f64 {
        w.max(1.0 / self.k)
    }
}

/// Draw the still part of a frame: links, flags, dots, selected and hovered
/// hosts, names.
/// Redrawn only when something changed.
///
/// Measured with 3000 hosts on a software canvas: what costs is pixels, not
/// calls (cached `Path2D`s gain nothing over culling what is out of view);
/// sub-pixel lines cost twice as much as 1 px ones, wide lines (links one
/// map unit wide at high zoom) even more, arcs three times as much as
/// rectangles. Hence: only what is in view, links always 1 px, tiny dots as
/// plain squares.
pub fn draw_hosts(ctx: &Ctx, width: f64, height: f64, dpr: f64, palette: &Palette, f: &Frame) {
    let vp = Viewport::setup(ctx, width, height, dpr, f.view);
    if let Some(repl) = f.repl {
        return draw_frozen(ctx, &vp, palette, f, repl);
    }
    let hosts: Vec<_> = f
        .layout
        .hosts
        .iter()
        .filter(|p| vp.seen(p.x, p.y))
        .collect();
    let solid = dash(&[]);

    // D31 links: host -> each of its assignments' nodes, in the host's
    // colour for that assignment (D30). Grouped (default): one plain
    // ribbon per (cluster, assignment), its width the number of hosts (the
    // hosts show their colours); its statistics only when its assignment
    // is hovered or selected; a host's own links only on demand (hovered
    // host, a ribbon opened by a click). Per host: every link (ribbons
    // only when zoomed far out, or for folded clusters).
    let tiny = DOT * vp.k < 3.0;
    if f.layout.links {
        let on_demand = f.layout.on_demand;
        let per_host = f.links == Links::PerHost && !on_demand;
        let fanned = fanned(f);
        let highlighted = |p: &crate::map::Placed, node: usize| {
            if on_demand {
                return f.clicked.contains(&node);
            }
            f.hovered == Some(p.host_id.as_str())
                || f.selected == Some(p.host_id.as_str())
                || fanned.contains(&(p.group, node))
        };
        let tones = [
            Tone::Ok,
            Tone::Bad,
            Tone::Warn,
            Tone::Unknown,
            Tone::Unassigned,
        ];
        if per_host && !tiny {
            ctx.set_line_width(1.0 / vp.k);
            ctx.set_global_alpha(0.35);
            for tone in tones {
                ctx.set_stroke_style_str(palette.tone(tone));
                ctx.begin_path();
                for (index, p) in f.layout.hosts.iter().enumerate() {
                    for &(node, t) in &p.links {
                        if t != tone {
                            continue;
                        }
                        // drawn below, in the job colour
                        if f.busy_links.contains(&(index, node)) {
                            continue;
                        }
                        let Some((nx, ny)) = f.layout.center(node) else {
                            continue;
                        };
                        let (ex, ey) = link_end(p.x, p.y, nx, ny);
                        if vp.segment_seen(p.x, p.y, ex, ey) {
                            ctx.move_to(p.x, p.y);
                            ctx.line_to(ex, ey);
                        }
                    }
                }
                ctx.stroke();
            }
            // links with a job in progress, in the job colour
            if !f.busy_links.is_empty() {
                ctx.set_global_alpha(0.8);
                ctx.set_stroke_style_str(&palette.job);
                ctx.begin_path();
                for &(index, node) in f.busy_links {
                    let (Some(p), Some((nx, ny))) =
                        (f.layout.hosts.get(index), f.layout.center(node))
                    else {
                        continue;
                    };
                    let (ex, ey) = link_end(p.x, p.y, nx, ny);
                    if vp.segment_seen(p.x, p.y, ex, ey) {
                        ctx.move_to(p.x, p.y);
                        ctx.line_to(ex, ey);
                    }
                }
                ctx.stroke();
            }
            ctx.set_global_alpha(1.0);
        }
        // ribbons; something hovered: the others fade; a job of its
        // assignment in progress on some of its hosts: the job colour
        let focus = !f.focus.is_empty() || f.hovered_bundle.is_some();
        ctx.set_line_cap("butt");
        for (i, bundle) in f.layout.bundles.iter().enumerate() {
            if !ribbon_drawn(f, bundle, tiny, &fanned) {
                continue;
            }
            let Some(((cx, cy), (ex, ey))) = f.layout.bundle_ends(bundle) else {
                continue;
            };
            if !vp.segment_seen(cx, cy, ex, ey) {
                continue;
            }
            let total: usize = bundle.tones.iter().sum();
            if total == 0 {
                continue;
            }
            let strong = f.focus.contains(&bundle.node)
                || f.hovered_bundle == Some(i)
                || f.opened.contains(&i);
            let pixels = crate::map::ribbon_pixels(total);
            ctx.set_line_width((if strong { pixels + 1.0 } else { pixels }) / vp.k);
            let busy = f.busy_ribbons.contains(&i);
            ctx.set_global_alpha(match (strong, busy, focus) {
                (_, true, _) => 0.85,
                (true, false, _) => 0.55,
                (false, false, false) => 0.3,
                (false, false, true) => 0.1,
            });
            let colour = if busy {
                &palette.job
            } else if strong {
                &palette.fg
            } else {
                &palette.muted
            };
            ctx.set_stroke_style_str(colour);
            // oriented: from the assignment, an arrow into its hosts'
            // outline (the assignment constrains these hosts)
            let (ux, uy, len) = unit(ex, ey, cx, cy);
            let head = (pixels * 1.1 + 7.0) / vp.k;
            let arrow = !tiny && len > 2.0 * head;
            let (bx, by) = if arrow {
                (cx - ux * head, cy - uy * head)
            } else {
                (cx, cy)
            };
            ctx.begin_path();
            ctx.move_to(ex, ey);
            ctx.line_to(bx, by);
            ctx.stroke();
            if arrow {
                ctx.set_fill_style_str(colour);
                ctx.begin_path();
                arrow_head(ctx, (cx, cy), (ux, uy), head, (pixels * 0.9 + 4.0) / vp.k);
                ctx.fill();
            }
        }
        ctx.set_global_alpha(1.0);
        // highlighted links (hovered / selected host, fanned ribbons),
        // drawn over the others, even when zoomed out; oriented like the
        // ribbons: a small arrow at the host
        ctx.set_line_width(vp.line(2.0 / vp.k).max(1.0 / vp.k));
        let (head, half) = (7.0 / vp.k, 3.5 / vp.k);
        // `None`: links with a job in progress, in the job colour
        for colour in tones.map(Some).into_iter().chain([None]) {
            let paint = colour.map_or(palette.job.as_str(), |tone| palette.tone(tone));
            ctx.set_stroke_style_str(paint);
            ctx.set_fill_style_str(paint);
            let mut arrows = Vec::new();
            ctx.begin_path();
            for (index, p) in f.layout.hosts.iter().enumerate() {
                for &(node, t) in &p.links {
                    let busy = f.busy_links.contains(&(index, node));
                    let of_colour = match colour {
                        Some(tone) => t == tone && !busy,
                        None => busy,
                    };
                    if !of_colour || !highlighted(p, node) {
                        continue;
                    }
                    let Some((nx, ny)) = f.layout.center(node) else {
                        continue;
                    };
                    let (ex, ey) = link_end(p.x, p.y, nx, ny);
                    if vp.segment_seen(p.x, p.y, ex, ey) {
                        let (ux, uy, len) = unit(ex, ey, p.x, p.y);
                        let tip = (p.x - ux * (DOT + 1.0), p.y - uy * (DOT + 1.0));
                        let room = len > DOT + 1.0 + 2.0 * head && !tiny;
                        let to = if room {
                            arrows.push((tip, (ux, uy)));
                            (tip.0 - ux * head, tip.1 - uy * head)
                        } else {
                            (p.x, p.y)
                        };
                        ctx.move_to(ex, ey);
                        ctx.line_to(to.0, to.1);
                    }
                }
            }
            ctx.stroke();
            if !arrows.is_empty() {
                ctx.begin_path();
                for (tip, u) in arrows {
                    arrow_head(ctx, tip, u, head, half);
                }
                ctx.fill();
            }
        }
    }

    // D33: links to assignments of another engine (never run on the host):
    // faint and dashed, only for a hovered or focused end
    let other_engine: Vec<(&crate::map::Placed, usize)> = hosts
        .iter()
        .flat_map(|p| p.incompatible.iter().map(move |&node| (*p, node)))
        .filter(|(p, node)| {
            if f.layout.on_demand {
                f.clicked.contains(node)
            } else {
                f.hovered == Some(p.host_id.as_str()) || f.focus.contains(node)
            }
        })
        .collect();
    if !other_engine.is_empty() {
        ctx.set_stroke_style_str(&palette.muted);
        ctx.set_global_alpha(0.5);
        ctx.set_line_width(vp.line(1.0));
        let _ = ctx.set_line_dash(&dash(&[4.0, 4.0]));
        ctx.begin_path();
        for (p, node) in other_engine {
            if let Some((nx, ny)) = f.layout.center(node) {
                let (ex, ey) = link_end(p.x, p.y, nx, ny);
                ctx.move_to(p.x, p.y);
                ctx.line_to(ex, ey);
            }
        }
        ctx.stroke();
        let _ = ctx.set_line_dash(&solid);
        ctx.set_global_alpha(1.0);
    }

    // flags (under the dots)
    if hosts.iter().any(|p| p.flag) {
        ctx.set_stroke_style_str(&palette.warn);
        ctx.set_line_width(vp.line(2.0));
        let _ = ctx.set_line_dash(&dash(&[3.0, 2.0]));
        ctx.begin_path();
        for p in hosts.iter().filter(|p| p.flag) {
            circle(ctx, p.x, p.y, DOT + 3.0);
        }
        ctx.stroke();
        let _ = ctx.set_line_dash(&solid);
    }
    // D28: agent-based hosts whose repository is behind its regency source
    if hosts.iter().any(|p| p.behind) {
        ctx.set_stroke_style_str(palette.tone(Tone::Warn));
        ctx.set_line_width(vp.line(2.0));
        ctx.begin_path();
        for p in hosts.iter().filter(|p| p.behind) {
            diamond(ctx, p.x, p.y, DOT + 2.5);
        }
        ctx.stroke();
    }

    // dots, one path per colour (a job in progress overrides the
    // compliance colour); a few pixels wide (zoomed out), squares without
    // outline look the same
    ctx.set_stroke_style_str(&palette.canvas);
    ctx.set_line_width(1.5);
    let busy = |p: &crate::map::Placed| {
        f.rings.contains_key(&p.host_id) || f.flashes.contains_key(&p.host_id)
    };
    let fills = [
        Tone::Ok,
        Tone::Bad,
        Tone::Warn,
        Tone::Unknown,
        Tone::Unassigned,
    ]
    .map(Some)
    .into_iter()
    .chain([None]);
    for fill in fills {
        let mut of_fill = hosts
            .iter()
            .filter(|p| match fill {
                Some(tone) => p.tone == tone && !busy(p) && !p.partial,
                None => busy(p),
            })
            .peekable();
        if of_fill.peek().is_none() {
            continue;
        }
        ctx.set_fill_style_str(fill.map_or(&palette.job, |tone| palette.tone(tone)));
        if tiny {
            for p in of_fill {
                ctx.fill_rect(p.x - DOT, p.y - DOT, 2.0 * DOT, 2.0 * DOT);
            }
        } else {
            ctx.begin_path();
            for p in of_fill {
                if p.agent_based {
                    diamond(ctx, p.x, p.y, DOT);
                } else {
                    circle(ctx, p.x, p.y, DOT);
                }
            }
            ctx.fill();
            ctx.stroke();
        }
    }
    // D33: partially assessed: the compliant colour, hatched
    let partial: Vec<&&crate::map::Placed> =
        hosts.iter().filter(|p| p.partial && !busy(p)).collect();
    if !partial.is_empty() {
        ctx.set_fill_style_str(&palette.ok);
        ctx.set_global_alpha(0.35);
        ctx.begin_path();
        for p in &partial {
            shape(ctx, p, DOT);
        }
        ctx.fill();
        ctx.set_global_alpha(1.0);
        ctx.set_stroke_style_str(&palette.ok);
        ctx.set_line_width(DOT / 3.5);
        ctx.begin_path();
        for p in &partial {
            for step in [-0.5, 0.0, 0.5] {
                let o = step * DOT * 1.4;
                ctx.move_to(p.x - DOT * 0.6 + o, p.y + DOT * 0.6 + o);
                ctx.line_to(p.x + DOT * 0.6 + o, p.y - DOT * 0.6 + o);
            }
        }
        ctx.stroke();
        ctx.set_stroke_style_str(&palette.ok);
        ctx.set_line_width(1.0);
        ctx.begin_path();
        for p in &partial {
            shape(ctx, p, DOT);
        }
        ctx.stroke();
    }
    if let Some(id) = f.selected {
        // an outer ring, at least a few pixels wide even when zoomed out
        ctx.set_stroke_style_str(&palette.accent);
        ctx.set_line_width(vp.line(2.0 / vp.k).max(1.5));
        ctx.begin_path();
        for p in f.layout.placements(id) {
            circle(ctx, p.x, p.y, (DOT + 4.0).max(7.0 / vp.k));
        }
        ctx.stroke();
    }
    // D32: selected by the assignment being edited: a solid ring
    if !f.preview.is_empty() {
        ctx.set_stroke_style_str(&palette.accent);
        ctx.set_line_width(vp.line(2.5 / vp.k).max(2.0));
        ctx.begin_path();
        for p in f.preview.iter().filter_map(|i| f.layout.hosts.get(*i)) {
            if vp.seen(p.x, p.y) {
                circle(ctx, p.x, p.y, (DOT + 5.5).max(7.0 / vp.k));
            }
        }
        ctx.stroke();
    }
    // picked (Ctrl + click, Shift + drag): a dashed ring
    if !f.picked.is_empty() {
        ctx.set_stroke_style_str(&palette.accent);
        ctx.set_line_width(vp.line(2.0 / vp.k).max(1.5));
        let _ = ctx.set_line_dash(&dash(&[3.0, 2.0]));
        ctx.begin_path();
        for p in f.picked.iter().filter_map(|i| f.layout.hosts.get(*i)) {
            if vp.seen(p.x, p.y) {
                circle(ctx, p.x, p.y, (DOT + 4.0).max(6.0 / vp.k));
            }
        }
        ctx.stroke();
        let _ = ctx.set_line_dash(&solid);
    }
    if let Some(id) = f.hovered {
        ctx.set_stroke_style_str(&palette.fg);
        ctx.set_line_width(vp.line(2.5));
        ctx.begin_path();
        for p in f.layout.placements(id) {
            circle(ctx, p.x, p.y, DOT);
        }
        ctx.stroke();
    }

    // D31: statistics of the ribbons of the hovered or selected
    // assignments, and of the hovered ribbon, at their middle, over
    // everything else
    if f.layout.links
        && f.links == Links::Grouped
        && (!f.focus.is_empty() || f.hovered_bundle.is_some())
    {
        for (_, bundle) in f
            .layout
            .bundles
            .iter()
            .enumerate()
            .filter(|(i, b)| f.focus.contains(&b.node) || f.hovered_bundle == Some(*i))
        {
            let Some(((cx, cy), (ex, ey))) = f.layout.bundle_ends(bundle) else {
                continue;
            };
            let (mx, my) = ((cx + ex) / 2.0, (cy + ey) / 2.0);
            if vp.seen(mx, my) {
                ribbon_label(ctx, palette, vp.k, mx, my, &bundle.tones);
            }
        }
    }

    // names, in map units like the dots (they grow and shrink with them),
    // in full; shown once readable (D57: from the zoom the user chose)
    let drawing = crate::prefs::map_drawing();
    if f.names && NAME_FONT * vp.k >= drawing.names_px {
        ctx.set_fill_style_str(&palette.muted);
        ctx.set_font(&format!("{NAME_FONT}px system-ui, sans-serif"));
        ctx.set_text_align("center");
        for p in &hosts {
            let _ = ctx.fill_text(&p.host_id, p.x, p.y + DOT + 1.0 + NAME_FONT);
        }
        // D33: the engine badge at the lower-right corner, from the same zoom
        for p in hosts.iter().filter(|_| drawing.engine_badges) {
            engine_badge(ctx, p.badge, p.x + DOT * 0.85, p.y + DOT * 0.85, DOT * 0.55);
        }
    }
    // D38: commented hosts, at every zoom (a note is for whoever looks)
    if !f.noted.is_empty() && drawing.comment_badges {
        for p in hosts.iter().filter(|p| f.noted.contains(&p.host_id)) {
            note_badge(ctx, palette, p.x + DOT * 0.85, p.y - DOT * 0.85, DOT * 0.6);
        }
    }
    // D45: paused hosts, at every zoom (an emergency fix in progress)
    for p in hosts
        .iter()
        .filter(|p| drawing.pause_badges && f.paused.contains(&p.host_id))
    {
        pause_badge(ctx, palette, p.x - DOT * 0.85, p.y - DOT * 0.85, DOT * 0.6);
    }
    for p in hosts
        .iter()
        .filter(|p| drawing.pause_badges && f.needs_runner.contains(&p.host_id))
    {
        runner_badge(ctx, palette, p.x - DOT * 0.85, p.y + DOT * 0.85, DOT * 0.6);
    }
}

/// D63: the badge of a host needing a runner: a red disc with an "R".
fn runner_badge(ctx: &Ctx, palette: &Palette, x: f64, y: f64, r: f64) {
    ctx.set_fill_style_str(&palette.canvas);
    ctx.begin_path();
    circle(ctx, x, y, r * 1.25);
    ctx.fill();
    ctx.set_fill_style_str("#d92d20");
    ctx.begin_path();
    circle(ctx, x, y, r);
    ctx.fill();
    ctx.set_fill_style_str("#ffffff");
    ctx.set_font(&format!("bold {}px system-ui, sans-serif", r * 1.3));
    ctx.set_text_align("center");
    ctx.set_text_baseline("middle");
    let _ = ctx.fill_text("R", x, y + r * 0.05);
    ctx.set_text_baseline("alphabetic");
}

/// D45: the badge of a paused host: an amber disc with two bars, ringed in
/// the canvas colour.
fn pause_badge(ctx: &Ctx, palette: &Palette, x: f64, y: f64, r: f64) {
    ctx.set_fill_style_str(&palette.canvas);
    ctx.begin_path();
    circle(ctx, x, y, r * 1.25);
    ctx.fill();
    ctx.set_fill_style_str("#f79009");
    ctx.begin_path();
    circle(ctx, x, y, r);
    ctx.fill();
    ctx.set_fill_style_str("#ffffff");
    let (w, h) = (r * 0.28, r * 1.0);
    ctx.fill_rect(x - r * 0.38, y - h / 2.0, w, h);
    ctx.fill_rect(x + r * 0.1, y - h / 2.0, w, h);
}

/// D38: the badge of a host with comments: a disc in the link colour with
/// an "i", ringed in the canvas colour to stand out of the host.
fn note_badge(ctx: &Ctx, palette: &Palette, x: f64, y: f64, r: f64) {
    ctx.set_fill_style_str(&palette.canvas);
    ctx.begin_path();
    circle(ctx, x, y, r * 1.25);
    ctx.fill();
    ctx.set_fill_style_str(&palette.accent);
    ctx.begin_path();
    circle(ctx, x, y, r);
    ctx.fill();
    ctx.set_fill_style_str("#ffffff");
    ctx.set_font(&format!("bold {}px Georgia, serif", r * 1.5));
    ctx.set_text_align("center");
    ctx.set_text_baseline("middle");
    let _ = ctx.fill_text("i", x, y + r * 0.08);
    ctx.set_text_baseline("alphabetic");
}

/// D34: the frozen map of REPL mode. Every host in one grey whatever its
/// state; the targets lit and ringed, the excluded ones crossed; the latest
/// command's result as a small dot at each host's upper-right corner; grey
/// links, no job colour.
fn draw_frozen(
    ctx: &Ctx,
    vp: &Viewport,
    palette: &Palette,
    f: &Frame,
    repl: &crate::repl::ReplFrame,
) {
    use crate::repl::Dot;
    let tiny = DOT * vp.k < 3.0;
    let hosts: Vec<_> = f
        .layout
        .hosts
        .iter()
        .filter(|p| vp.seen(p.x, p.y))
        .collect();
    // links: one faint grey
    if f.layout.links {
        ctx.set_global_alpha(0.25);
        ctx.set_stroke_style_str(&palette.muted);
        ctx.set_line_cap("butt");
        for bundle in &f.layout.bundles {
            let Some(((cx, cy), (ex, ey))) = f.layout.bundle_ends(bundle) else {
                continue;
            };
            if !vp.segment_seen(cx, cy, ex, ey) {
                continue;
            }
            let total: usize = bundle.tones.iter().sum();
            ctx.set_line_width(crate::map::ribbon_pixels(total) / vp.k);
            ctx.begin_path();
            ctx.move_to(ex, ey);
            ctx.line_to(cx, cy);
            ctx.stroke();
        }
        ctx.set_global_alpha(1.0);
    }
    // hosts: selected light grey, the others dim, the excluded crossed
    let paint =
        |hosts: &mut dyn Iterator<Item = &&crate::map::Placed>, colour: &str, alpha: f64| {
            ctx.set_global_alpha(alpha);
            ctx.set_fill_style_str(colour);
            if tiny {
                for p in hosts {
                    ctx.fill_rect(p.x - DOT, p.y - DOT, 2.0 * DOT, 2.0 * DOT);
                }
            } else {
                ctx.begin_path();
                for p in hosts {
                    shape(ctx, p, DOT);
                }
                ctx.fill();
            }
            ctx.set_global_alpha(1.0);
        };
    let selected = |p: &crate::map::Placed| repl.selected.contains(&p.host_id);
    let excluded = |p: &crate::map::Placed| repl.excluded.contains(&p.host_id);
    paint(
        &mut hosts.iter().filter(|p| !selected(p) && !excluded(p)),
        &palette.unknown,
        0.35,
    );
    paint(
        &mut hosts.iter().filter(|p| excluded(p)),
        &palette.unknown,
        0.5,
    );
    paint(&mut hosts.iter().filter(|p| selected(p)), &palette.fg, 0.9);
    if !tiny {
        // excluded: ⊘
        ctx.set_stroke_style_str(&palette.muted);
        ctx.set_line_width(vp.line(1.5));
        ctx.begin_path();
        for p in hosts.iter().filter(|p| excluded(p)) {
            circle(ctx, p.x, p.y, DOT + 1.0);
            ctx.move_to(p.x - DOT * 0.7, p.y + DOT * 0.7);
            ctx.line_to(p.x + DOT * 0.7, p.y - DOT * 0.7);
        }
        ctx.stroke();
    }
    // the results tab shown: its hosts lit; the host looked at, marked
    if !repl.shown.is_empty() {
        ctx.set_fill_style_str(&palette.accent);
        ctx.set_global_alpha(0.35);
        ctx.begin_path();
        for p in hosts.iter().filter(|p| repl.shown.contains(&p.host_id)) {
            circle(ctx, p.x, p.y, (DOT + 7.0).max(9.0 / vp.k));
        }
        ctx.fill();
        ctx.set_global_alpha(1.0);
    }
    if let Some(focus) = &repl.focus {
        ctx.set_stroke_style_str(&palette.warn);
        ctx.set_line_width(vp.line(3.0 / vp.k).max(2.5));
        ctx.begin_path();
        for p in f.layout.placements(focus) {
            circle(ctx, p.x, p.y, (DOT + 9.0).max(12.0 / vp.k));
        }
        ctx.stroke();
    }
    // targets: the accent ring
    ctx.set_stroke_style_str(&palette.accent);
    ctx.set_line_width(vp.line(2.0 / vp.k).max(1.5));
    ctx.begin_path();
    for p in hosts.iter().filter(|p| selected(p)) {
        circle(ctx, p.x, p.y, (DOT + 3.5).max(6.0 / vp.k));
    }
    ctx.stroke();
    // the latest command's results
    if !repl.dots.is_empty() {
        let r = (DOT * 0.45).max(2.5 / vp.k);
        for p in &hosts {
            let Some(dot) = repl.dots.get(&p.host_id) else {
                continue;
            };
            let (x, y) = (p.x + DOT * 0.85, p.y - DOT * 0.85);
            ctx.begin_path();
            circle(ctx, x, y, r);
            match dot {
                Dot::Pending => {
                    ctx.set_stroke_style_str(&palette.fg);
                    ctx.set_line_width(r / 2.5);
                    ctx.stroke();
                }
                _ => {
                    ctx.set_fill_style_str(match dot {
                        Dot::Running => &palette.job,
                        Dot::Ok => &palette.ok,
                        Dot::Changed => &palette.accent,
                        _ => &palette.bad,
                    });
                    ctx.fill();
                    ctx.set_stroke_style_str(&palette.canvas);
                    ctx.set_line_width(r / 3.0);
                    ctx.stroke();
                }
            }
        }
    }
    if let Some(id) = f.hovered {
        ctx.set_stroke_style_str(&palette.fg);
        ctx.set_line_width(vp.line(2.5));
        ctx.begin_path();
        for p in f.layout.placements(id) {
            circle(ctx, p.x, p.y, DOT);
        }
        ctx.stroke();
    }
    let drawing = crate::prefs::map_drawing();
    if f.names && NAME_FONT * vp.k >= drawing.names_px {
        ctx.set_fill_style_str(&palette.muted);
        ctx.set_font(&format!("{NAME_FONT}px system-ui, sans-serif"));
        ctx.set_text_align("center");
        for p in &hosts {
            let _ = ctx.fill_text(&p.host_id, p.x, p.y + DOT + 1.0 + NAME_FONT);
        }
        for p in hosts.iter().filter(|_| drawing.engine_badges) {
            engine_badge(ctx, p.badge, p.x + DOT * 0.85, p.y + DOT * 0.85, DOT * 0.55);
        }
    }
}

/// D33: an engine's badge, a disc with its first letter in the colours of
/// its logo: Regent (`R`, black on light grey), Ansible (`A`, white on black).
pub fn engine_badge(ctx: &Ctx, letter: char, x: f64, y: f64, r: f64) {
    let (disc, ink) = badge_colours(letter);
    ctx.set_fill_style_str(disc);
    ctx.begin_path();
    circle(ctx, x, y, r);
    ctx.fill();
    ctx.set_fill_style_str(ink);
    ctx.set_font(&format!("bold {}px system-ui, sans-serif", r * 1.4));
    ctx.set_text_align("center");
    ctx.set_text_baseline("middle");
    let _ = ctx.fill_text(&letter.to_string(), x, y + r * 0.08);
    ctx.set_text_baseline("alphabetic");
}

/// (disc, letter) colours of an engine badge.
pub fn badge_colours(letter: char) -> (&'static str, &'static str) {
    match letter {
        'A' => ("#000000", "#ffffff"),
        _ => ("#d9d9d9", "#000000"),
    }
}

fn shape(ctx: &Ctx, p: &crate::map::Placed, r: f64) {
    if p.agent_based {
        diamond(ctx, p.x, p.y, r);
    } else {
        circle(ctx, p.x, p.y, r);
    }
}

/// A ribbon's statistics: a pill at (`x`, `y`) with its hosts per state,
/// problems first, each a number in its state's colour after a dot of it; the same size in
/// pixels at every zoom (`k`: pixels per map unit).
fn ribbon_label(ctx: &Ctx, palette: &Palette, k: f64, x: f64, y: f64, tones: &[usize; 5]) {
    let parts = ribbon_parts(tones);
    if parts.is_empty() {
        return;
    }
    let px = 1.0 / k;
    let (dot, gap, sep, pad, height) = (3.5 * px, 4.0 * px, 10.0 * px, 8.0 * px, 20.0 * px);
    ctx.set_font(&format!("600 {}px system-ui, sans-serif", 11.0 * px));
    let widths: Vec<f64> = parts
        .iter()
        .map(|(_, text)| ctx.measure_text(text).map(|m| m.width()).unwrap_or(0.0))
        .collect();
    let width = widths.iter().map(|w| 2.0 * dot + gap + w).sum::<f64>()
        + sep * (parts.len() - 1) as f64
        + 2.0 * pad;
    let (left, top) = (x - width / 2.0, y - height / 2.0);
    let r = height / 2.0;
    ctx.begin_path();
    ctx.move_to(left + r, top);
    ctx.line_to(left + width - r, top);
    let _ = ctx.arc(left + width - r, y, r, -FRAC_PI_2, FRAC_PI_2);
    ctx.line_to(left + r, top + height);
    let _ = ctx.arc(left + r, y, r, FRAC_PI_2, 3.0 * FRAC_PI_2);
    ctx.close_path();
    ctx.set_global_alpha(0.92);
    ctx.set_fill_style_str(&palette.canvas);
    ctx.fill();
    ctx.set_global_alpha(1.0);
    ctx.set_line_width(px);
    ctx.set_stroke_style_str(&palette.muted);
    ctx.stroke();
    ctx.set_text_align("left");
    ctx.set_text_baseline("middle");
    let mut at = left + pad;
    for ((tone, text), w) in parts.iter().zip(widths) {
        ctx.set_fill_style_str(palette.tone(*tone));
        ctx.begin_path();
        circle(ctx, at + dot, y, dot);
        ctx.fill();
        at += 2.0 * dot + gap;
        let _ = ctx.fill_text(text, at, y + 0.5 * px);
        at += w + sep;
    }
    ctx.set_text_baseline("alphabetic");
}

/// What a ribbon's label says: its hosts per state, as bare numbers
/// (their colour says the state), problems first, states without hosts
/// left out.
pub fn ribbon_parts(tones: &[usize; 5]) -> Vec<(Tone, String)> {
    [
        Tone::Bad,
        Tone::Warn,
        Tone::Unknown,
        Tone::Ok,
        Tone::Unassigned,
    ]
    .into_iter()
    .filter_map(|tone| {
        let n = tones[tone.rank() as usize];
        (n > 0).then(|| (tone, n.to_string()))
    })
    .collect()
}

/// Call `render` on every animation frame until `alive` turns false.
pub fn animate(alive: Arc<AtomicBool>, mut render: impl FnMut(f64) + 'static) {
    type Callback = Closure<dyn FnMut(f64)>;
    let slot: Rc<RefCell<Option<Callback>>> = Rc::new(RefCell::new(None));
    let again = slot.clone();
    let request = |callback: &Callback| {
        if let Some(window) = web_sys::window() {
            let _ = window.request_animation_frame(callback.as_ref().unchecked_ref());
        }
    };
    *slot.borrow_mut() = Some(Closure::new(move |now: f64| {
        if !alive.load(Ordering::Relaxed) {
            // drops this closure: the loop ends
            let _ = again.borrow_mut().take();
            return;
        }
        render(now);
        if let Some(callback) = again.borrow().as_ref() {
            request(callback);
        }
    }));
    if let Some(callback) = slot.borrow().as_ref() {
        request(callback);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ribbon_labels_put_problems_first() {
        // indexed by rank: ok, bad, warn, unknown, unassigned
        let parts: Vec<String> = ribbon_parts(&[40, 3, 0, 2, 0])
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        assert_eq!(parts, ["3", "2", "40"]);
        assert!(ribbon_parts(&[0; 5]).is_empty());
    }

    #[test]
    fn view_maps_pixels_like_svg_meet() {
        // 1000 × 500 map units in a 400 × 400 element: width limits, 2.5 units/px
        let view = View {
            cx: 0.0,
            cy: 0.0,
            w: 1000.0,
            h: 500.0,
        };
        assert_eq!(view.units_per_pixel(400.0, 400.0), 2.5);
        assert_eq!(view.map_point(200.0, 200.0, 400.0, 400.0), (0.0, 0.0));
        assert_eq!(view.map_point(0.0, 0.0, 400.0, 400.0), (-500.0, -500.0));
    }
}
