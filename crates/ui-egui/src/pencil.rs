//! Pencil mode (Preferences › Sketch, web app): a pen selects and fingers move the view.
//!
//! With the preference on:
//! - a pen tap adds an item to the selection or takes it out, and a pen tap on empty space
//!   clears the selection (`viewport::show`, `pen_select`);
//! - a pen double-tap selects the whole body, or the whole sketch, of the item under it
//!   ([`whole`]);
//! - a finger that goes down in the open view never clicks there: the press the browser makes
//!   for it is taken out of the frame ([`filter`]), and the touch itself is left for navigation
//!   (touchscreen orbit, pan and pinch read the touch events, not the press). A finger on a
//!   panel, a window, a button over the view or the view's axes still clicks as usual;
//! - a finger double-tap on a planar face selects the face and starts a sketch on it
//!   ([`finger_double_tap`]).
//!
//! The platform says what a contact is: the web app's pointer listeners see `pointerType`
//! before eframe does ([`PlatformTaps`]). eframe runs a frame on `pointerdown`, before the
//! browser's touch events arrive, so a finger is known from `finger_down` in that frame and from
//! its touch events after it.

use egui::{Event, PointerButton, Pos2, RawInput, TouchPhase};
use serde_json::json;

use crate::SolveApp;
use crate::dialogs::{self, Kind};
use crate::ui_kit::{Container, Surface};
use crate::viewport::{Hit, Proj};
use solidcraft_engine::Sel;
use solidcraft_engine::geom::prelude::*;

/// The longest touch that still counts as a tap, in seconds.
const TAP_TIME: f64 = 0.4;
/// The farthest a finger may move and still tap, in points.
const TAP_SLOP: f32 = 12.0;
/// The longest gap between the two taps of a double-tap, in seconds.
const DOUBLE_TAP_TIME: f64 = 0.4;
/// The farthest apart the two taps of a double-tap may be, in points.
const DOUBLE_TAP_SLOP: f32 = 24.0;
/// How long a pen must stay still before area selection arms, in seconds.
const LONG_TAP_DELAY: f64 = 0.35;
/// Delay before showing the radial long-tap ring so quick taps don't flicker, in seconds.
const LONG_TAP_RING_DELAY: f64 = 0.08;
/// The farthest a pen may drift during a long-tap hold, in points.
const LONG_TAP_SLOP: f32 = 10.0;
/// A finger reported down whose touch events never come stops holding presses back after this
/// long, in seconds.
const ORPHAN_TIME: f64 = 1.0;
/// The most fingers followed at once.
const MAX_CONTACTS: usize = 16;
/// The most pen touches followed at once.
const MAX_PENS: usize = 16;
/// How far a pen tip's lift may be from the release egui sees and still be the pen's, in points.
/// Safari reports an Apple Pencil's lift twice, as `pointerup` and as `touchend`, a few points
/// apart (3.2 points on an iPad), and eframe makes a release of each, often in one frame.
pub const PEN_RELEASE_SLOP: f32 = 12.0;

/// Whether the release at `at` is the pen tip's lifted at `pen`.
pub(crate) fn is_pen_release(pen: Option<Pos2>, at: Pos2) -> bool {
    pen.is_some_and(|pen| pen.is_finite() && at.is_finite() && pen.distance(at) <= PEN_RELEASE_SLOP)
}

/// What the platform knows about this frame's contacts and egui doesn't.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlatformTaps {
    /// Where a pen tip was pressed in this frame.
    pub pen_press: Option<Pos2>,
    /// Where a pen tip was lifted: the primary release at this point is a pen tap.
    pub pen_release: Option<Pos2>,
    /// Where a finger went down on the app's canvas since the last frame.
    pub finger_down: Option<Pos2>,
    /// A pen tip is on the screen now.
    pub pen_down: bool,
    /// Touches the platform names a stylus's since the last frame. Safari sends touch events for
    /// an Apple Pencil as well as pen pointer events, and eframe hands them on as egui touches.
    pub stylus: Vec<egui::TouchId>,
    /// Native egui emits its compatibility pointer events after the touch event.
    pub native_touch: bool,
    /// The pen lost capture without a release.
    pub pen_cancelled: bool,
}

/// One finger on the screen.
#[derive(Clone, Copy, Debug)]
struct Contact {
    device: egui::TouchDeviceId,
    id: egui::TouchId,
    start: Pos2,
    at: Pos2,
    since: f64,
    moved: bool,
}

/// Pen long-tap state for arming Area Selection without a button or modifier key.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum PenHold {
    #[default]
    Idle,
    Waiting {
        origin: Pos2,
        since: f64,
    },
    AreaSelection {
        origin: Pos2,
    },
    Cancelled,
}

/// The fingers on the view while Pencil mode is on.
#[derive(Debug, Default)]
pub(crate) struct Fingers {
    /// A finger that went down in the open view is still down: primary presses are held back.
    holding: bool,
    /// When `holding` began, for a finger whose touch events never come.
    held_since: f64,
    contacts: Vec<Contact>,
    /// More than one finger was down during this touch: it is a gesture, not a tap.
    several: bool,
    /// The last finger tap in the view: where and when it ended.
    last_tap: Option<(Pos2, f64)>,
    /// A finger double-tap in the view, for the viewport to act on.
    pub(crate) double_tap: Option<Pos2>,
    /// A finger single tap in the view (also the first tap of a double-tap), for the viewport.
    pub(crate) tap: Option<Pos2>,
    /// Touches that are a pen's, not a finger's: they are left out of the frame.
    pens: Vec<egui::TouchId>,
    /// Whether the platform reports a pen tip currently on the screen.
    pen_down: bool,
    /// Pen long-tap state for arming box/area selection.
    pen_hold: PenHold,
    pen_box_release: Option<Pos2>,
    pen_cancelled: bool,
    /// The native touch whose own pen stream currently owns the primary pointer.
    native_pen: Option<(egui::TouchId, Pos2)>,
    native_compat: Option<(egui::TouchId, bool)>,
}

/// Whether `p` is on the open view: inside it, not under a panel or a window over it, and not on
/// the view's axes.
fn in_view(app: &SolveApp, ctx: &egui::Context, p: Pos2) -> bool {
    let Some(rect) = app.viewport.rect else { return false };
    p.is_finite()
        && crate::toolbar::design_shown(app)
        && rect.contains(p)
        && !crate::shell::covered(app, p)
        && !app.viewport.axes.is_some_and(|axes| axes.contains(p))
        && app.viewport.layer.is_some_and(|layer| ctx.layer_id_at(p).is_none_or(|at| at == layer))
}

/// Before the frame: while a finger that went down in the open view is down, take the primary
/// presses and releases the browser makes for it out of the frame, and note finger double-taps.
/// A pen's touches (Safari's for an Apple Pencil) are not a finger's: they leave the frame, so
/// neither this nor touchscreen navigation takes the pen for a finger, and its presses stay.
/// Does nothing with Pencil mode off.
pub(crate) fn filter(app: &mut SolveApp, ctx: &egui::Context, raw: &mut RawInput, taps: &PlatformTaps) {
    let finger_down = taps.finger_down;
    if !enabled(app) {
        app.viewport.fingers = Fingers::default();
        return;
    }
    if taps.native_touch {
        normalize_native(app, ctx, raw, taps);
    } else if taps.pen_down || app.viewport.fingers.pen_down {
        reserve_browser_box_taps(app, raw, taps);
    }
    let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time));
    update_pen_hold(app, ctx, raw, taps, now);
    if let Some(p) = finger_down
        && in_view(app, ctx, p)
    {
        let fingers = &mut app.viewport.fingers;
        if !fingers.holding {
            fingers.held_since = now;
        }
        fingers.holding = true;
    }
    let touches: Vec<_> = raw
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Touch { device_id, id, phase, pos, .. } => Some((*device_id, *id, *phase, *pos)),
            _ => None,
        })
        .collect();
    let mut pen_touches = Vec::new();
    for (device, id, phase, pos) in touches {
        let fingers = &mut app.viewport.fingers;
        let pen = if taps.native_touch {
            false
        } else if phase == TouchPhase::Start {
            taps.stylus.contains(&id)
        } else {
            fingers.pens.contains(&id)
        };
        if pen {
            match phase {
                TouchPhase::Start if fingers.pens.len() < MAX_PENS && !fingers.pens.contains(&id) => fingers.pens.push(id),
                TouchPhase::End | TouchPhase::Cancel => fingers.pens.retain(|p| *p != id),
                _ => {}
            }
            pen_touches.push(id);
            continue;
        }
        let starts_in_view = phase == TouchPhase::Start && in_view(app, ctx, pos);
        let fingers = &mut app.viewport.fingers;
        match phase {
            TouchPhase::Start => {
                if fingers.contacts.is_empty() {
                    fingers.several = false;
                    if starts_in_view {
                        if !fingers.holding {
                            fingers.held_since = now;
                        }
                        fingers.holding = true;
                    }
                } else {
                    fingers.several = true;
                }
                if pos.is_finite() && fingers.contacts.len() < MAX_CONTACTS && !fingers.contacts.iter().any(|c| c.device == device && c.id == id) {
                    fingers.contacts.push(Contact { device, id, start: pos, at: pos, since: now, moved: false });
                }
            }
            TouchPhase::Move => {
                if let Some(c) = fingers.contacts.iter_mut().find(|c| c.device == device && c.id == id)
                    && pos.is_finite()
                {
                    c.moved |=
                        solidcore_ops::point_distance([f64::from(pos.x), f64::from(pos.y), 0.0], [f64::from(c.start.x), f64::from(c.start.y), 0.0])
                            .map_or(true, |distance| distance.value > f64::from(TAP_SLOP));
                    c.at = pos;
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                let Some(i) = fingers.contacts.iter().position(|c| c.device == device && c.id == id) else { continue };
                let c = fingers.contacts.remove(i);
                let end = if pos.is_finite() { pos } else { c.at };
                if phase == TouchPhase::End
                    && !c.moved
                    && end.distance(c.start) <= TAP_SLOP
                    && let Some((_, filter)) = app.viewport.touch_box_buttons.iter().find(|(rect, _)| rect.contains(c.start) && rect.contains(end))
                {
                    app.viewport.touch_box_filter = *filter;
                }
                let tap = phase == TouchPhase::End
                    && !fingers.pen_down
                    && fingers.holding
                    && !fingers.several
                    && !c.moved
                    && fingers.contacts.is_empty()
                    && now - c.since <= TAP_TIME
                    && end.distance(c.start) <= TAP_SLOP;
                if tap {
                    match fingers.last_tap.take() {
                        Some((at, when)) if now - when <= DOUBLE_TAP_TIME && end.distance(at) <= DOUBLE_TAP_SLOP => fingers.double_tap = Some(end),
                        _ => {
                            fingers.last_tap = Some((end, now));
                            fingers.tap = Some(end);
                        }
                    }
                } else {
                    // A drag, a hold or a gesture between two taps: they are not a double-tap.
                    fingers.last_tap = None;
                }
            }
        }
    }
    if !pen_touches.is_empty() {
        drop_pen_touches(raw, &pen_touches);
    }
    let fingers = &mut app.viewport.fingers;
    if !fingers.holding {
        return;
    }
    // A touch's press is also where egui learns the finger is (eframe sends no move before it):
    // the press becomes a move there, so the view still knows the finger is over it and
    // touchscreen navigation can take the gesture, but nothing is clicked.
    for e in raw.events.iter_mut().filter(|_| !taps.native_touch) {
        if let Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } = *e {
            let pen = if pressed { taps.pen_press } else { taps.pen_release };
            if !is_pen_release(pen, pos) {
                *e = Event::PointerMoved(pos);
            }
        }
    }
    // The last finger has lifted (its release was just taken out), or a finger reported down
    // never sent its touch events: presses are the pointer's again.
    let lifted =
        fingers.contacts.is_empty() && raw.events.iter().any(|e| matches!(e, Event::Touch { phase: TouchPhase::End | TouchPhase::Cancel, .. }));
    let orphaned = fingers.contacts.is_empty() && now - fingers.held_since > ORPHAN_TIME;
    if lifted || orphaned {
        fingers.holding = false;
        fingers.several = false;
    }
}

/// A browser may also report a finger tap on the box filter as a mouse press. The raw touch
/// still selects the filter, while the pen keeps the viewport's primary pointer until lift.
fn reserve_browser_box_taps(app: &SolveApp, raw: &mut RawInput, taps: &PlatformTaps) {
    if app.viewport.touch_box_buttons.is_empty() {
        return;
    }
    let on_filter = |pos| app.viewport.touch_box_buttons.iter().any(|(rect, _)| rect.contains(pos));
    let mut at: Vec<_> = taps.finger_down.into_iter().filter(|&pos| on_filter(pos)).collect();
    at.extend(raw.events.iter().filter_map(|event| match event {
        Event::Touch { id, pos, .. } if !taps.stylus.contains(id) && !app.viewport.fingers.pens.contains(id) && on_filter(*pos) => Some(*pos),
        _ => None,
    }));
    if !at.is_empty() {
        raw.events.retain(|event| match event {
            Event::PointerMoved(pos) | Event::PointerButton { button: PointerButton::Primary, pos, .. } => {
                !at.iter().any(|finger| is_pen_release(Some(*finger), *pos))
            }
            Event::PointerGone => false,
            _ => true,
        });
    }
}

/// Decode the native touch before its associated compatibility events. Pen motion has its own
/// pointer stream even when egui-winit is emulating the first finger as the mouse.
fn normalize_native(app: &mut SolveApp, ctx: &egui::Context, raw: &mut RawInput, taps: &PlatformTaps) {
    let mut events = std::mem::take(&mut raw.events).into_iter().peekable();
    let mods = ctx.input(|i| i.modifiers);
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: mods };
    while let Some(event) = events.next() {
        let Event::Touch { id, phase, pos, .. } = event else {
            raw.events.push(event);
            continue;
        };
        let starts_in_view = phase == TouchPhase::Start && in_view(app, ctx, pos);
        let fingers = &mut app.viewport.fingers;
        let is_pen = taps.stylus.contains(&id) || fingers.native_pen.is_some_and(|(owner, _)| owner == id);
        if phase == TouchPhase::Start && fingers.native_compat.is_none() {
            fingers.native_compat = Some((id, starts_in_view));
        }
        let compat = fingers.native_compat.filter(|(owner, _)| *owner == id);
        if compat.is_some() && matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
            fingers.native_compat = None;
        }
        let pen_has_pointer = is_pen || fingers.native_pen.is_some() || taps.pen_down;
        if compat.is_some_and(|(_, inside)| inside || pen_has_pointer) {
            if pen_has_pointer
                && matches!(phase, TouchPhase::Start | TouchPhase::Move)
                && matches!(events.peek(), Some(Event::PointerMoved(at)) if is_pen_release(Some(pos), *at))
            {
                events.next();
            }
            if !pen_has_pointer
                && phase == TouchPhase::Start
                && matches!(events.peek(), Some(Event::PointerMoved(at)) if is_pen_release(Some(pos), *at))
                && let Some(motion) = events.next()
            {
                // The camera still needs a position in the viewport when the first finger lands.
                raw.events.push(motion);
            }
            if matches!(phase, TouchPhase::Start | TouchPhase::End)
                && matches!(events.peek(), Some(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, .. })
                    if *pressed == (phase == TouchPhase::Start) && is_pen_release(Some(pos), *at))
            {
                events.next();
            }
            if matches!(phase, TouchPhase::End | TouchPhase::Cancel) && matches!(events.peek(), Some(Event::PointerGone)) {
                events.next();
            }
        }
        if !is_pen {
            raw.events.push(event);
            continue;
        }
        if !pos.is_finite() {
            continue;
        }
        match phase {
            TouchPhase::Start if fingers.native_pen.is_none() && !taps.pen_cancelled => {
                fingers.native_pen = Some((id, pos));
                raw.events.extend([Event::PointerMoved(pos), button(pos, true)]);
            }
            TouchPhase::Move if fingers.native_pen.is_some_and(|(owner, _)| owner == id) => {
                fingers.native_pen = Some((id, pos));
                raw.events.push(Event::PointerMoved(pos));
            }
            TouchPhase::End | TouchPhase::Cancel if fingers.native_pen.is_some_and(|(owner, _)| owner == id) => {
                fingers.native_pen = None;
                raw.events.push(button(pos, false));
            }
            _ => {}
        }
    }
    if (taps.pen_cancelled || !raw.focused)
        && let Some((id, pos)) = app.viewport.fingers.native_pen.take()
    {
        if app.viewport.fingers.native_compat.is_some_and(|(owner, _)| owner == id) {
            app.viewport.fingers.native_compat = None;
        }
        raw.events.extend([button(pos, false), Event::PointerGone]);
    }
}

/// Take a pen's touches out of the frame, with what eframe makes of them: for `touchstart` a
/// primary press just before the touch, for `touchend` a primary release and the pointer gone.
/// The pen's own pointer events already press and release, so each pen tap is then one click,
/// not the two (a double-click) that egui would otherwise count, and the hover stays.
fn drop_pen_touches(raw: &mut RawInput, pen_touches: &[egui::TouchId]) {
    let mut kept: Vec<Event> = Vec::with_capacity(raw.events.len());
    for e in raw.events.drain(..) {
        match &e {
            Event::Touch { id, phase, .. } if pen_touches.contains(id) => {
                // eframe pushes what it makes of a touch right before the touch itself: one of
                // each, so the pen's own press or release before them stays.
                let pressed = |k: &Event| matches!(k, Event::PointerButton { button: PointerButton::Primary, pressed: true, .. });
                let released = |k: &Event| matches!(k, Event::PointerButton { button: PointerButton::Primary, pressed: false, .. });
                match phase {
                    TouchPhase::Start => {
                        if kept.last().is_some_and(pressed) {
                            kept.pop();
                        }
                    }
                    TouchPhase::End | TouchPhase::Cancel => {
                        if kept.last().is_some_and(|k| matches!(k, Event::PointerGone)) {
                            kept.pop();
                        }
                        if kept.last().is_some_and(released) {
                            kept.pop();
                        }
                    }
                    TouchPhase::Move => {}
                }
            }
            _ => kept.push(e),
        }
    }
    raw.events = kept;
}

/// A finger double-tap at `p`: on a planar face of a body, select the face and start a sketch on
/// it (the view turns to face it as New Sketch does). Only with nothing else under way: no tool,
/// window or open sketch. Returns whether a sketch started.
pub(crate) fn finger_double_tap(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    if app.tool.is_some() || app.dialog.is_some() || app.session.active_sketch.is_some() {
        return false;
    }
    let face = crate::viewport::pick(app, proj, p).into_iter().find_map(|hit| match hit {
        Hit::Face { body, index, point } => Some(Sel::Face { body, index, point }),
        _ => None,
    });
    let Some(face) = face else { return false };
    if app.run("select.set", json!({ "items": [face.clone()] })).is_err() {
        return false;
    }
    match crate::dialogs::start_sketch(app, &face) {
        Ok(()) => true,
        Err(why) => {
            app.set_status(why, true);
            false
        }
    }
}

/// Whether a finger tap may select: nothing else under way that owns the view's clicks.
fn finger_may_select(app: &SolveApp) -> bool {
    app.preferences.shapr_mode && app.tool.is_none() && app.dialog.is_none() && app.viewport.context_menu.is_none()
}

/// The topmost selectable item under `p`, with the hit it came from.
fn finger_pick(app: &mut SolveApp, proj: &Proj, p: Pos2) -> Option<(Hit, Sel)> {
    let hits = crate::viewport::pick_cached(app, proj, p);
    crate::viewport::candidate(app, &hits)
}

/// Shapr mode: a finger tap at `p` toggles the item under it in the selection (a face of a body,
/// a sketch curve, ...); a tap on empty space clears the selection. Returns whether it acted.
pub(crate) fn finger_tap(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    if !finger_may_select(app) {
        return false;
    }
    let sel = finger_pick(app, proj, p).map(|(_, sel)| sel);
    let add = sel.is_some();
    crate::viewport::select(app, sel, add, true);
    true
}

/// Shapr mode: a finger double-tap at `p` selects the whole body (or sketch) of the item under
/// it. The first tap toggled that item; it gives way to the whole. Returns whether it acted.
pub(crate) fn finger_double_tap_select(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    if !finger_may_select(app) {
        return false;
    }
    let Some((hit, part)) = finger_pick(app, proj, p) else { return false };
    let Some(whole) = whole(app, &hit) else { return false };
    let mut items: Vec<Sel> = app.session.selection.iter().filter(|s| **s != part && !whole.contains(s)).cloned().collect();
    items.extend(whole);
    app.run("select.set", json!({ "items": items })).is_ok()
}

/// Shapr mode: what a pen stroke that starts at `p` outside any sketch sketches on. A planar
/// body face under the pen comes first; elsewhere the origin plane that faces the view most.
pub(crate) fn auto_sketch_target(app: &SolveApp, proj: &Proj, p: Pos2) -> Sel {
    let first = crate::viewport::pick(app, proj, p).into_iter().find(|h| !matches!(h, Hit::Plane { .. }));
    if let Some(Hit::Face { body, index, point }) = first
        && dialogs::planar_face(&app.session, &body, index).is_some()
    {
        return Sel::Face { body, index, point };
    }
    let (_, dir) = proj.ray(p);
    let name = [("XY", dir.z), ("XZ", dir.y), ("YZ", dir.x)]
        .into_iter()
        .filter(|(_, d)| d.is_finite())
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .map_or("XY", |(name, _)| name);
    Sel::Plane { name: name.into() }
}

/// Shapr mode: open a sketch for a pen stroke starting at `p` outside any sketch, without
/// turning the view. Returns whether a sketch is now open.
pub(crate) fn auto_start_sketch(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    let target = auto_sketch_target(app, proj, p);
    match dialogs::start_sketch_in_place(app, &target) {
        Ok(()) => app.session.active_sketch.is_some(),
        Err(why) => {
            app.set_status(why, true);
            false
        }
    }
}

/// What a pen double-tap on `hit` selects: the whole body of a face, edge or vertex; the whole
/// sketch of a sketch curve, point or profile (every curve of the sketch being edited, or the
/// sketch itself for another one). Nothing for anything else.
pub(crate) fn whole(app: &SolveApp, hit: &Hit) -> Option<Vec<Sel>> {
    match hit {
        Hit::Face { body, .. } | Hit::Edge { body, .. } | Hit::Vertex { body, .. } => Some(vec![Sel::Body { name: body.clone() }]),
        Hit::SketchCurve { sketch, .. }
        | Hit::SketchPoint { sketch, .. }
        | Hit::SketchPoint3d { sketch, .. }
        | Hit::SketchMidpoint { sketch, .. }
        | Hit::Profile { sketch, .. } => {
            if app.session.active_sketch == Some(*sketch) {
                let state = crate::open_meshing::session_world(&app.session);
                let ss = state.sketch(*sketch)?;
                let curves: Vec<Sel> = ss
                    .sketch
                    .curves
                    .iter()
                    .map(|c| &c.id)
                    .chain(ss.sketch.wires.iter().map(|w| &w.id))
                    .map(|id| Sel::SketchCurve { id: id.clone(), sketch: None })
                    .collect();
                (!curves.is_empty()).then_some(curves)
            } else {
                Some(vec![Sel::Feature { id: *sketch }])
            }
        }
        _ => None,
    }
}

/// Update the pen long-tap hold state machine for Area Selection.
fn update_pen_hold(app: &mut SolveApp, ctx: &egui::Context, raw: &RawInput, taps: &PlatformTaps, now: f64) {
    let can_hold = app.tool.is_none() && app.dialog.is_none() && app.viewport.context_menu.is_none();
    let pen_pos = raw.events.iter().rev().find_map(|e| match *e {
        Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } if p.is_finite() => Some(p),
        _ => None,
    });
    let pen_pressed_in_view = taps.pen_press.filter(|&p| {
        can_hold
            && in_view(app, ctx, p)
            && !app.viewport.rect.is_some_and(|r| {
                let proj = crate::viewport::projection(app, r);
                selection_handle_at(app, &proj, p) || body_triad(app).is_some_and(|t| crate::gizmo::contains_pointer(&proj, &t, p))
            })
    });
    let fingers = &mut app.viewport.fingers;
    fingers.pen_down = taps.pen_down;
    fingers.pen_cancelled = taps.pen_cancelled || (!raw.focused && fingers.pen_down);
    fingers.pen_box_release = match fingers.pen_hold {
        PenHold::AreaSelection { origin } if !fingers.pen_cancelled && taps.pen_press.is_none() && taps.pen_release.is_some() => Some(origin),
        _ => None,
    };

    if let Some(origin) = pen_pressed_in_view {
        fingers.pen_hold = PenHold::Waiting { origin, since: now };
        app.viewport.touch_box_filter = BoxFilter::default();
        return;
    }
    if !taps.pen_down || taps.pen_release.is_some() || !can_hold || fingers.pen_cancelled {
        fingers.pen_hold = PenHold::Idle;
        return;
    }
    if let PenHold::Waiting { origin, since } = fingers.pen_hold {
        if let Some(pos) = pen_pos
            && pos.distance(origin) > LONG_TAP_SLOP
        {
            fingers.pen_hold = PenHold::Cancelled;
        } else if now - since >= LONG_TAP_DELAY {
            fingers.pen_hold = PenHold::AreaSelection { origin };
        }
    }
}

/// The combined touch workflow enables pen input without modifying the individual preferences.
pub(crate) fn enabled(app: &SolveApp) -> bool {
    app.preferences.pencil_mode || app.preferences.shapr_mode
}

/// Whether the platform reports a pen tip currently down.
pub(crate) fn is_pen_down(app: &SolveApp) -> bool {
    enabled(app) && app.viewport.fingers.pen_down
}

/// Whether the pen is currently holding still waiting for long-tap Area Selection to arm.
pub(crate) fn pen_hold_waiting(app: &SolveApp) -> bool {
    enabled(app) && matches!(app.viewport.fingers.pen_hold, PenHold::Waiting { .. })
}

/// Origin and normalized progress (`0.0..=1.0`) for the radial long-tap activation ring.
pub(crate) fn pen_hold_progress(app: &SolveApp, now: f64) -> Option<(Pos2, f32)> {
    if !enabled(app) {
        return None;
    }
    let PenHold::Waiting { origin, since } = app.viewport.fingers.pen_hold else {
        return None;
    };
    let elapsed = now - since;
    if elapsed < LONG_TAP_RING_DELAY {
        return None;
    }
    let progress = ((elapsed - LONG_TAP_RING_DELAY) / (LONG_TAP_DELAY - LONG_TAP_RING_DELAY)).clamp(0.0, 1.0) as f32;
    Some((origin, progress))
}

/// Origin of an armed pen long-tap Area Selection, once the hold has completed.
pub(crate) fn pen_area_selection_origin(app: &SolveApp) -> Option<Pos2> {
    if !enabled(app) {
        return None;
    }
    match app.viewport.fingers.pen_hold {
        PenHold::AreaSelection { origin } => Some(origin),
        _ => app.viewport.fingers.pen_box_release,
    }
}

pub(crate) fn capture_cancelled(app: &SolveApp) -> bool {
    app.viewport.fingers.pen_cancelled
}

/// Match complete selections before offering operations that use fewer or different operands.
pub(crate) fn contextual_actions(app: &SolveApp) -> Vec<(&'static str, &'static str)> {
    let sel = &app.session.selection;
    let planar = |s: &Sel| matches!(s, Sel::Face { body, index, .. } if dialogs::planar_face(&app.session, body, *index).is_some());
    let all = |pred: &dyn Fn(&Sel) -> bool| !sel.is_empty() && sel.iter().all(pred);
    let ids: &[&str] = match sel.as_slice() {
        [Sel::Face { body: a, .. }, Sel::Face { body: b, .. }] if a != b && all(&planar) => &["solid.align", "solid.replace_face", "inspect.measure"],
        [a, b] if profile_and_axis(app, a, b) || profile_and_axis(app, b, a) => &["solid.revolve", "inspect.measure"],
        [f @ Sel::Face { body, index, .. }] if planar(f) => {
            if dialogs::blend_feature(&app.session, body, *index).is_some() {
                &["solid.press_pull", "solid.offset_face", "sketch.create", "solid.extrude", "inspect.measure"]
            } else {
                &["solid.offset_face", "sketch.create", "solid.extrude", "solid.shell", "inspect.measure"]
            }
        }
        [Sel::Face { body, index, .. }] if dialogs::blend_feature(&app.session, body, *index).is_some() => {
            &["solid.press_pull", "solid.offset_face", "inspect.measure"]
        }
        _ if all(&|s| matches!(s, Sel::Face { .. })) && one_body(sel) => &["solid.offset_face", "solid.shell", "inspect.measure"],
        _ if all(&|s| matches!(s, Sel::Edge { .. })) && one_body(sel) => &["solid.fillet", "solid.chamfer", "inspect.measure"],
        _ if all(&|s| matches!(s, Sel::Profile { .. }))
            && sel
                .iter()
                .all(|s| matches!((s, sel.first()), (Sel::Profile { sketch, .. }, Some(Sel::Profile { sketch: first, .. })) if sketch == first)) =>
        {
            &["solid.extrude", "inspect.measure"]
        }
        _ if all(&|s| matches!(s, Sel::Body { .. })) => &["solid.move", "inspect.measure"],
        [Sel::Vertex { .. }] | [Sel::Vertex { .. }, Sel::Vertex { .. }] => &["inspect.measure"],
        [Sel::SketchCurve { .. } | Sel::ExternalSketchCurve { .. }] if app.session.active_sketch.is_none() => &["sketch.edit", "inspect.measure"],
        _ => &[],
    };
    ids.iter().filter_map(|id| solidcraft_engine::find_command(id).filter(|c| c.info(&app.session).enabled).map(|c| (c.id, c.label))).collect()
}

fn profile_and_axis(app: &SolveApp, profile: &Sel, axis: &Sel) -> bool {
    matches!(profile, Sel::Profile { .. })
        && matches!(axis, Sel::Axis { .. } | Sel::Edge { .. } | Sel::Face { .. })
        && dialogs::takes_as_axis(&app.session, axis)
}

fn one_body(items: &[Sel]) -> bool {
    fn body_name(item: &Sel) -> Option<&str> {
        match item {
            Sel::Face { body, .. } | Sel::Edge { body, .. } => Some(body.as_str()),
            _ => None,
        }
    }
    let first = items.first().and_then(body_name);
    first.is_some() && items.iter().all(|item| body_name(item) == first)
}

fn start_context_command(app: &mut SolveApp, id: &str) {
    let pair = match (id, app.session.selection.as_slice()) {
        ("solid.align" | "solid.replace_face", [a @ Sel::Face { body, .. }, b @ Sel::Face { .. }]) => {
            Some((Sel::Body { name: body.clone() }, a.clone(), b.clone()))
        }
        _ => None,
    };
    app.start(id);
    if let (Some((body, from, to)), Some(d)) = (pair, app.dialog.as_mut()) {
        match (id, d.inputs.as_mut_slice()) {
            ("solid.align", [bodies, source, target]) => {
                bodies.items = vec![body];
                source.items = vec![from];
                target.items = vec![to];
            }
            ("solid.replace_face", [source, target]) => {
                source.items = vec![from];
                target.items = vec![to];
            }
            _ => {}
        }
    }
}

/// Selection-first shortcuts in the viewport. The first two commands stay visible and More
/// holds the remaining valid commands and sketch actions.
pub(crate) fn show_contextual_actions(app: &mut SolveApp, ui: &mut egui::Ui, overlay_rect: egui::Rect) {
    if (!enabled(app) && !app.preferences.direct_interaction)
        || app.tool.is_some()
        || app.dialog.is_some()
        || app.start_after_roll.is_some()
        || app.viewport.context_menu.is_some()
        || crate::select_other::is_open(app)
        || app.viewport.boxsel.is_some()
        || app.session.selection.is_empty()
    {
        return;
    }
    let mut sketch_items = if app.preferences.shapr_mode
        && app.session.active_sketch.is_some()
        && app.session.selection.iter().all(|sel| matches!(sel, Sel::SketchCurve { .. } | Sel::SketchPoint { .. } | Sel::SketchConstraint { .. }))
    {
        crate::context_menu::sketch_constraint_items(app)
    } else {
        Vec::new()
    };
    sketch_items.sort_by_key(|item| !item.icon.starts_with("c_") && item.id != "sketch.dimension");
    let actions = contextual_actions(app);
    if actions.is_empty() && sketch_items.is_empty() {
        return;
    }
    let id = egui::Id::unique("pencil_actions");
    let more_id = id.with("more");
    let selection = &app.session.selection;
    let expanded = ui.data(|d| d.get_temp::<Vec<Sel>>(more_id)).as_ref() == Some(selection);
    let pos = egui::pos2(overlay_rect.center().x, overlay_rect.top() + solidcraft_theme::Tokens::get().space_8);
    let mut choice = None;
    let mut sketch_choice = None;
    let visible = if overlay_rect.width() < 370.0 { 1 } else { 2 };
    let command = |ui: &mut egui::Ui, id, label| {
        let response = touch_button(ui, solidcraft_ui_text::tr_command(id, label));
        crate::scenario::publish_handle(&format!("touch_action:{id}"), response.rect.center());
        response
    };
    Container::new(ui.ctx(), Surface::Popup)
        .area(id)
        .fixed_pos(pos)
        .pivot(egui::Align2::CENTER_TOP)
        .order(egui::Order::Foreground)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            let frame = Container::popup_frame(ui.style());
            Container::show_backing(ui, frame, |ui| {
                ui.horizontal(|ui| {
                    for &(id, label) in actions.iter().take(visible) {
                        if command(ui, id, label).clicked() {
                            choice = Some(id);
                        }
                    }
                    let remaining = visible.saturating_sub(actions.len());
                    for item in sketch_items.iter().take(remaining) {
                        if touch_button(ui, solidcraft_ui_text::tr_label(&item.label)).clicked() {
                            sketch_choice = Some(item.clone());
                        }
                    }
                    if actions.len() + sketch_items.len() > visible {
                        if touch_button(ui, app.tr("ui.app_bar_more")).clicked() {
                            if expanded {
                                ui.data_mut(|d| d.remove::<Vec<Sel>>(more_id));
                            } else {
                                ui.data_mut(|d| d.insert_temp(more_id, selection.clone()));
                            }
                        }
                    }
                });
                if expanded {
                    egui::ScrollArea::vertical().max_height(overlay_rect.height() * 0.55).show(ui, |ui| {
                        for &(id, label) in actions.iter().skip(visible) {
                            if command(ui, id, label).clicked() {
                                choice = Some(id);
                            }
                        }
                        for item in sketch_items.iter().skip(visible.saturating_sub(actions.len())) {
                            if touch_button(ui, solidcraft_ui_text::tr_label(&item.label)).clicked() {
                                sketch_choice = Some(item.clone());
                            }
                        }
                    });
                }
            });
        });
    if choice.is_some() || sketch_choice.is_some() {
        ui.data_mut(|d| d.remove::<Vec<Sel>>(more_id));
    }
    if let Some(id) = choice {
        start_context_command(app, id);
    } else if let Some(item) = sketch_choice {
        crate::context_menu::run_item(app, &item, pos);
    }
}

fn touch_button(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>) -> egui::Response {
    let t = solidcraft_theme::Tokens::get();
    ui.add(egui::Button::new(label).min_size(egui::vec2(t.space_24, t.space_24 + t.space_16 + t.space_4)))
}

/// The operation offered by a selection arrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionGizmoKind {
    FacePull,
    ProfileExtrude,
    EdgeBlend,
}

/// 3D selection arrow descriptor (base point + unit direction in world space).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectionGizmo {
    pub base: solidcore_record::Vec3,
    pub dir: solidcore_record::Vec3,
    pub kind: SelectionGizmoKind,
}

/// Compute the idle selection handle and its world-space axis.
pub(crate) fn selection_gizmo(app: &SolveApp) -> Option<SelectionGizmo> {
    if !app.preferences.shapr_mode
        || app.tool.is_some()
        || app.dialog.is_some()
        || app.start_after_roll.is_some()
        || app.viewport.context_menu.is_some()
        || app.viewport.boxsel.is_some()
        || crate::select_other::is_open(app)
    {
        return None;
    }
    let st = crate::open_meshing::session_world(&app.session);
    match app.session.selection.as_slice() {
        [Sel::Face { body, index, point }] => {
            let dir = dialogs::face_handle_normal(&app.session, body, *index, *point)?;
            Some(SelectionGizmo { base: *point, dir, kind: SelectionGizmoKind::FacePull })
        }
        [Sel::Profile { sketch, index }] => {
            let ss = st.sketch(*sketch)?;
            let plane = crate::canvas::profile_plane(app, *sketch)?;
            let profile = ss.profiles.get(*index)?;
            let base = plane.to_world(profile.region.interior_point());
            Some(SelectionGizmo { base, dir: plane.normal(), kind: SelectionGizmoKind::ProfileExtrude })
        }
        [Sel::Edge { body, index, point }, rest @ ..] if rest.iter().all(|sel| matches!(sel, Sel::Edge { body: other, .. } if other == body)) => {
            let dir = st.body(body).and_then(|b| crate::canvas::blend_grow_dir(&b.mesh(), *index, *point))?;
            Some(SelectionGizmo { base: *point, dir, kind: SelectionGizmoKind::EdgeBlend })
        }
        _ => None,
    }
}

fn selection_gizmo_screen(g: &SelectionGizmo, proj: &Proj) -> Option<(Pos2, Pos2)> {
    let a = proj.to_screen(g.base)?;
    let b_world = proj.to_screen(g.base + g.dir)?;
    let delta = b_world - a;
    let len = delta.length();
    // In a normal-to-sketch view the extrusion axis points through the screen.
    let dir2 = if len > 0.05 { delta / len } else { egui::vec2(0.0, -1.0) };
    Some((a, a + dir2 * 44.0))
}

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_sq();
    if l2 <= 1e-6 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// Paint the selection arrow before a tool owns it.
pub(crate) fn paint_selection_gizmo(app: &SolveApp, painter: &egui::Painter, proj: &Proj) {
    let Some(g) = selection_gizmo(app) else { return };
    let Some((a, tip)) = selection_gizmo_screen(&g, proj) else { return };
    let t = solidcraft_theme::Tokens::get();
    let col = t.sketch_accent;
    let dir = (tip - a).normalized();
    let perp = egui::vec2(-dir.y, dir.x);
    painter.line_segment([a, tip], egui::Stroke::new(2.5, col));
    let head = tip - dir * 10.0;
    painter.add(egui::Shape::convex_polygon(vec![tip, head + perp * 5.5, head - perp * 5.5], col, egui::Stroke::NONE));
    painter.circle_filled(a, 4.0, col);
    painter.circle_stroke(tip, 7.0, egui::Stroke::new(1.5, col));

    crate::scenario::publish_handle("touch_selection_arrow", tip);
}

/// A capture made on an idle selection arrow. The starting projection stays fixed while an
/// active sketch closes or the view animates. The tool's expression drives its normal preview.
pub(crate) struct SelectionPull {
    command: &'static str,
    session_uid: u64,
    gizmo: SelectionGizmo,
    projection: Proj,
    press: Pos2,
    current: Pos2,
    finished: bool,
}

pub(crate) fn body_triad(app: &SolveApp) -> Option<crate::gizmo::Triad> {
    if !app.preferences.shapr_mode
        || app.tool.is_some()
        || app.dialog.is_some()
        || app.viewport.context_menu.is_some()
        || app.viewport.boxsel.is_some()
        || crate::select_other::is_open(app)
        || app.session.active_sketch.is_some()
        || app.session.selection.is_empty()
        || !app.session.selection.iter().all(|sel| matches!(sel, Sel::Body { .. }))
    {
        return None;
    }
    crate::dialogs_move::triad(app, &dialogs::Dialog::for_command(app, "solid.move")?)
}

pub(crate) fn show_body_gizmo(
    app: &mut SolveApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    proj: &Proj,
    triad: &crate::gizmo::Triad,
    press: Option<Pos2>,
) -> bool {
    let id = egui::Id::unique("sc_move_triad");
    let step = crate::canvas::snap_step(app.cam.half_height());
    let Some(drag) = crate::gizmo::show_from_viewport(ui, painter, proj, id, triad, step, press) else { return false };
    app.start("solid.move");
    let Some(mut d) = app.dialog.take() else {
        crate::gizmo::cancel(ui.ctx(), id);
        return false;
    };
    let moving = matches!(d.kind, Kind::Move { .. });
    if moving {
        crate::dialogs_move::drag(app, &mut d, drag);
    } else {
        crate::gizmo::cancel(ui.ctx(), id);
    }
    app.dialog = Some(d);
    moving
}

pub(crate) fn selection_handle_at(app: &SolveApp, proj: &Proj, press: Pos2) -> bool {
    selection_gizmo(app)
        .and_then(|g| selection_gizmo_screen(&g, proj))
        .is_some_and(|(base, tip)| dist_to_segment(press, base, tip) <= 12.0 && press.distance(base) > 10.0)
}

pub(crate) fn start_selection_gizmo_drag(app: &mut SolveApp, proj: &Proj, press: Pos2, current: Pos2) -> bool {
    if !selection_handle_at(app, proj, press) {
        return false;
    }
    let Some(gizmo) = selection_gizmo(app) else { return false };
    let Some((base, tip)) = selection_gizmo_screen(&gizmo, proj) else { return false };
    let command = match gizmo.kind {
        SelectionGizmoKind::FacePull => "solid.offset_face",
        SelectionGizmoKind::ProfileExtrude => "solid.extrude",
        SelectionGizmoKind::EdgeBlend => {
            if (current - press).dot(tip - base) >= 0.0 {
                "solid.fillet"
            } else {
                "solid.chamfer"
            }
        }
    };
    app.start(command);
    app.viewport.selection_pull =
        Some(SelectionPull { command, session_uid: app.session.uid, gizmo, projection: *proj, press, current, finished: false });
    update_selection_pull(app, Some(current), false);
    true
}

pub(crate) fn update_selection_pull(app: &mut SolveApp, at: Option<Pos2>, finished: bool) {
    let Some(mut pull) = app.viewport.selection_pull.take() else { return };
    if pull.session_uid != app.session.uid {
        return;
    }
    if let Some(at) = at.filter(|p| p.is_finite()) {
        pull.current = at;
    }
    pull.finished |= finished;
    let Some(d) = app.dialog.as_mut() else {
        if app.start_after_roll.as_ref().is_some_and(|(id, _)| id == pull.command) {
            app.viewport.selection_pull = Some(pull);
        }
        return;
    };
    if d.command() != Some(pull.command) {
        return;
    }
    let proj = &pull.projection;
    let g = &pull.gizmo;
    let along = |p| crate::canvas::along(proj, p, g.base, g.dir);
    let Some((base, tip)) = selection_gizmo_screen(g, proj) else { return };
    let projected = proj.to_screen(g.base + g.dir).is_some_and(|one| base.distance(one) > 0.05);
    let along_delta = projected.then(|| along(pull.current).zip(along(pull.press))).flatten().map(|(to, from)| to - from);
    let fallback = || {
        let delta = (pull.current - pull.press).dot((tip - base).normalized());
        f64::from(delta) * (2.0 * proj.cam.half_height() / f64::from(proj.rect.height().max(1.0)))
    };
    let mut distance = along_delta.filter(|v| v.is_finite()).unwrap_or_else(fallback);
    if g.kind == SelectionGizmoKind::EdgeBlend {
        distance *= if pull.command == "solid.fillet" { 1.0 } else { -1.0 };
        distance = distance.max(0.0);
    }
    if let Some((_, _, value)) = d.primary() {
        *value = crate::canvas::format_len(&app.session.doc, distance);
    }
    if !pull.finished {
        crate::tool_modifiers::set_manipulator_dragging(true);
        app.viewport.selection_pull = Some(pull);
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BoxFilter {
    #[default]
    All,
    Bodies,
    Faces,
    Edges,
}

impl BoxFilter {
    pub(crate) fn mask(self) -> crate::selection::Accept {
        use crate::selection::{BODIES, EDGES, FACES, PROFILES};
        match self {
            Self::All => BODIES | EDGES | FACES | PROFILES,
            Self::Bodies => BODIES,
            Self::Faces => FACES,
            Self::Edges => EDGES,
        }
    }
}

pub(crate) fn show_touch_box_filters(app: &mut SolveApp, ui: &mut egui::Ui, view: egui::Rect) {
    app.viewport.touch_box_buttons.clear();
    if !app.preferences.shapr_mode || !is_pen_down(app) || app.viewport.boxsel.is_none() || app.session.active_sketch.is_some() {
        return;
    }
    let mut filter = app.viewport.touch_box_filter;
    let mut buttons = Vec::new();
    touch_sheet(ui, view, "touch_box_filter", |ui| {
        ui.horizontal(|ui| {
            for (choice, label) in
                [(BoxFilter::All, "ui.all"), (BoxFilter::Bodies, "ui.bodies"), (BoxFilter::Faces, "Faces"), (BoxFilter::Edges, "Edges")]
            {
                let t = solidcraft_theme::Tokens::get();
                let button =
                    egui::Button::new(app.tr(label)).selected(choice == filter).min_size(egui::vec2(t.space_24, t.space_24 + t.space_16 + t.space_4));
                let response = ui.add(button);
                buttons.push((response.rect, choice));
                if response.clicked() {
                    filter = choice;
                }
            }
        });
    });
    app.viewport.touch_box_buttons = buttons;
    app.viewport.touch_box_filter = filter;
}

pub(crate) struct Keypad {
    command: &'static str,
    label: &'static str,
    text: String,
    replace: bool,
}

fn editing_command(d: &dialogs::Dialog) -> Option<&'static str> {
    d.command().filter(|id| matches!(*id, "solid.extrude" | "solid.offset_face" | "solid.fillet" | "solid.chamfer" | "solid.move"))
}

pub(crate) fn confirm_on_background(app: &mut SolveApp, ctx: &egui::Context) -> bool {
    if app.viewport.selection_pull.is_some()
        || app.viewport.touch_keypad.is_some()
        || app.applying.is_some()
        || ctx.memory(|m| m.focused().is_some() || m.had_focus_last_frame(egui::Id::unique("sc_canvas_value")))
    {
        return false;
    }
    let Some(d) = app.dialog.as_ref().filter(|d| editing_command(d).is_some() && !d.awaiting_pick && d.error.is_none()) else { return false };
    if !crate::preview::current(app, d) {
        return false;
    }
    dialogs::confirm(app);
    true
}

fn touch_sheet(ui: &egui::Ui, view: egui::Rect, id: &str, body: impl FnOnce(&mut egui::Ui)) {
    let t = solidcraft_theme::Tokens::get();
    Container::new(ui.ctx(), Surface::Popup)
        .area(egui::Id::unique(id))
        .fixed_pos(egui::pos2(view.center().x, view.top() + t.space_8))
        .pivot(egui::Align2::CENTER_TOP)
        .order(egui::Order::Foreground)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            let frame = Container::popup_frame(ui.style());
            Container::show_backing(ui, frame, body);
        });
}

pub(crate) fn show_tool_controls(app: &mut SolveApp, ui: &egui::Ui, view: egui::Rect) {
    let mut keypad = app.viewport.touch_keypad.take();
    if !app.preferences.shapr_mode || app.viewport.selection_pull.is_some() || app.applying.is_some() {
        return;
    }
    let Some(d) = app.dialog.as_ref() else { return };
    let Some(command) = editing_command(d) else { return };
    let can_apply = !d.awaiting_pick
        && d.error.is_none()
        && if d.preview_enabled { crate::preview::current(app, d) } else { dialogs::apply_commands(app, d).is_ok() };
    let Some(mut d) = app.dialog.take() else { return };
    let selected = match &d.kind {
        Kind::Extrude { operation, auto_op, .. } => Some((*operation, *auto_op)),
        _ => None,
    };
    let copy = (command == "solid.move").then(|| d.extra.get("copy").and_then(serde_json::Value::as_bool).unwrap_or_default());
    let mut operation_choice = None;
    let mut copy_choice = None;
    let mut pick_pivot = false;
    let mut apply = false;
    let mut cancel = false;
    let mut keypad_open = keypad.take().filter(|k| k.command == command && d.primary().is_some_and(|(label, _, _)| k.label == label));
    let mut write_value = None;
    let mut close_keypad = false;
    touch_sheet(ui, view, "touch_tool_controls", |ui| {
        if let Some(pad) = keypad_open.as_mut() {
            let t = solidcraft_theme::Tokens::get();
            ui.horizontal(|ui| {
                ui.label(solidcraft_ui_text::tr_label(pad.label));
                ui.add_sized([2.0 * t.space_24, t.space_24], egui::Label::new(&pad.text));
            });
            for row in [["7", "8", "9"], ["4", "5", "6"], ["1", "2", "3"], ["-", "0", "."]] {
                ui.horizontal(|ui| {
                    for key in row {
                        let response = touch_button(ui, key);
                        crate::scenario::publish_handle(&format!("touch_key:{key}"), response.rect.center());
                        if response.clicked() {
                            edit_keypad(pad, key);
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                if touch_button(ui, app.tr("prefs.touch_backspace")).clicked() {
                    pad.text.pop();
                    pad.replace = false;
                }
                if touch_button(ui, app.tr("ui.cancel")).clicked() {
                    close_keypad = true;
                } else {
                    let response = touch_button(ui, app.tr("ui.apply"));
                    crate::scenario::publish_handle("touch_accept_value", response.rect.center());
                    if response.clicked() {
                        write_value = Some(pad.text.clone());
                        close_keypad = true;
                    }
                }
            });
            return;
        }
        ui.horizontal(|ui| {
            if let Some((label, _, value)) = d.primary() {
                let response = touch_button(ui, format!("{}  {}", solidcraft_ui_text::tr_label(label), value));
                crate::scenario::publish_handle("touch_value", response.rect.center());
                if response.clicked() {
                    keypad_open = Some(Keypad { command, label, text: value.clone(), replace: true });
                }
            }
            if let Some((operation, auto)) = selected {
                let auto_label = app.tr("ui.3d_mouse_driver_auto");
                let label = dialogs::OP_LABELS.get(operation).copied().map(solidcraft_ui_text::tr_label).unwrap_or_default();
                egui::ComboBox::from_id_salt("touch_extrude_result")
                    .selected_text(if auto { format!("{auto_label} ({label})") } else { label.to_owned() })
                    .show_ui(ui, |ui| {
                        if touch_button(ui, auto_label).clicked() {
                            operation_choice = Some(None);
                            ui.close();
                        }
                        for (i, label) in dialogs::OP_LABELS.into_iter().enumerate() {
                            if touch_button(ui, solidcraft_ui_text::tr_label(label)).clicked() {
                                operation_choice = Some(Some(i));
                                ui.close();
                            }
                        }
                    });
            }
            if let Some(copy) = copy {
                let checked = if copy { "✓ " } else { "" };
                if touch_button(ui, format!("{checked}{}", app.tr("library.action_copy"))).clicked() {
                    copy_choice = Some(!copy);
                }
                if matches!(d.kind, Kind::Move { mode: crate::dialogs_move::FREE, .. }) {
                    pick_pivot = touch_button(ui, solidcraft_ui_text::tr_label("Pivot")).clicked();
                }
            }
            let response = ui.add_enabled_ui(can_apply, |ui| touch_button(ui, app.tr("ui.apply"))).inner;
            crate::scenario::publish_handle("touch_apply", response.rect.center());
            apply = response.clicked();
            cancel = touch_button(ui, app.tr("ui.cancel")).clicked();
        });
    });
    if let Some(operation) = operation_choice {
        dialogs::choose_extrude_operation(&mut d, operation);
    }
    if let Some(copy) = copy_choice {
        d.extra.insert("copy".into(), json!(copy));
    }
    if pick_pivot && d.inputs.get(1).is_some() {
        d.active = 1;
        d.awaiting_pick = true;
    }
    if let Some(text) = write_value
        && let Some((_, _, value)) = d.primary()
    {
        *value = text;
    }
    app.viewport.touch_keypad = if close_keypad { None } else { keypad_open };
    app.dialog = Some(d);
    if cancel {
        dialogs::cancel(app);
    } else if apply {
        dialogs::confirm(app);
    }
}

fn edit_keypad(pad: &mut Keypad, key: &str) {
    if pad.replace {
        pad.text.clear();
        pad.replace = false;
    }
    if key == "-" {
        if pad.text.starts_with('-') {
            pad.text.remove(0);
        } else {
            pad.text.insert(0, '-');
        }
    } else if pad.text.len() < 128 {
        pad.text.push_str(key);
    }
}
