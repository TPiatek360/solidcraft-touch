//! Pen and touch modeling (Preferences › Pen & Touch, `shapr_mode`): selection-first actions and
//! direct handles for a pen, with fingers left to move the view.
//!
//! With the preference on:
//! - a column of every command that fits the selection runs down the left of the view
//!   ([`show_contextual_actions`]): a flat face offers Offset Face, Sketch, Extrude, Shell and
//!   more, edges Fillet and Chamfer, a body Move, Mirror, Scale and Split, two or more bodies
//!   Combine, two faces Align, with Delete and Measure last; in a sketch, the selection's
//!   constraints;
//! - one selected face, profile or set of edges shows an arrow ([`selection_gizmo`]); dragging it
//!   starts Offset Face, Extrude or Fillet (Chamfer when pulled the other way) with the value
//!   following the pen, previewed live ([`start_selection_pull`], [`update_selection_pull`]);
//! - selected bodies show the Move triad, and dragging one of its handles starts Move with that
//!   drag ([`body_triad`], [`show_body_gizmo`]);
//! - while one of those commands is open, a strip at the top of the view holds its value (a tap
//!   opens a keypad), Extrude's operation, Move's Copy and Pivot, Apply and Cancel
//!   ([`show_tool_controls`]); a pen tap on empty space applies it ([`confirm_on_background`]);
//! - a pen stroke outside any sketch that starts on nothing sketches on the origin plane that faces
//!   the view most ([`default_plane`], with `pencil::sketch_stroke`);
//! - a finger double-tap selects the whole body or sketch under it ([`finger_double_tap`]).
//!
//! Pen hold and area selection, its filter chips, finger taps and finger navigation while a tool
//! is open come from Pencil mode and Select Other, which this preference also turns on
//! (`pencil::enabled`).

use egui::Pos2;
use serde_json::json;

use crate::SolveApp;
use crate::dialogs::{self, Kind};
use crate::ui_kit::{self, Container, Surface};
use crate::viewport::Proj;
use solidcraft_engine::doc::expr::Kind as ValueKind;
use cad_values::Vec3;
use solidcraft_engine::Sel;
use solidcraft_engine::geom::prelude::*;

/// Whether the preference is on.
pub(crate) fn on(app: &SolveApp) -> bool {
    app.preferences.shapr_mode
}

/// What touch modeling keeps between frames.
#[derive(Default)]
pub(crate) struct State {
    /// A drag on a selection arrow, while its command follows the pen.
    pub(crate) pull: Option<SelectionPull>,
    /// The tool strip's keypad, while it is open.
    keypad: Option<Keypad>,
    /// A tap on the idle arrow or its label started this command: open the keypad on its value
    /// once its window is up.
    keypad_for: Option<&'static str>,
    /// The keypad for a selected sketch element's measure: it adds a dimension with the value.
    sketch_pad: Option<(Keypad, String, &'static str)>,
}

/// The commands offered for the selection, best first: a match for the whole selection before
/// commands that take fewer or other operands, Delete and Measure last. Each is `(id, label)`,
/// enabled for it now.
pub(crate) fn contextual_actions(app: &SolveApp) -> Vec<(&'static str, &'static str)> {
    let sel = &app.session.selection;
    let planar = |s: &Sel| matches!(s, Sel::Face { body, index, .. } if dialogs::planar_face(&app.session, body, *index).is_some());
    let all = |pred: &dyn Fn(&Sel) -> bool| !sel.is_empty() && sel.iter().all(pred);
    let blend = |s: &Sel| matches!(s, Sel::Face { body, index, .. } if dialogs::blend_feature(&app.session, body, *index).is_some());
    let ids: &[&str] = match sel.as_slice() {
        [Sel::Face { body: a, .. }, Sel::Face { body: b, .. }] if a != b && all(&planar) => &["solid.align", "solid.replace_face", "inspect.measure"],
        [a, b] if profile_and_axis(app, a, b) || profile_and_axis(app, b, a) => &["solid.revolve", "inspect.measure"],
        [f] if planar(f) && blend(f) => &[
            "solid.offset_face",
            "solid.press_pull",
            "sketch.create",
            "solid.extrude",
            "solid.draft",
            "solid.split_face",
            "selection.delete",
            "inspect.measure",
        ],
        [f] if planar(f) => &[
            "solid.offset_face",
            "sketch.create",
            "solid.extrude",
            "solid.shell",
            "solid.draft",
            "solid.split_face",
            "solid.transform_face",
            "selection.delete",
            "inspect.measure",
        ],
        [f] if blend(f) => &["solid.offset_face", "solid.press_pull", "solid.split_face", "selection.delete", "inspect.measure"],
        _ if all(&|s| matches!(s, Sel::Face { .. })) && one_body(sel) => {
            &["solid.offset_face", "solid.shell", "solid.draft", "solid.split_face", "selection.delete", "inspect.measure"]
        }
        _ if all(&|s| matches!(s, Sel::Edge { .. })) => &["solid.fillet", "solid.chamfer", "inspect.measure"],
        _ if all(&|s| matches!(s, Sel::Profile { .. }))
            && sel
                .iter()
                .all(|s| matches!((s, sel.first()), (Sel::Profile { sketch, .. }, Some(Sel::Profile { sketch: first, .. })) if sketch == first)) =>
        {
            &["solid.extrude", "inspect.measure"]
        }
        [Sel::Body { .. }] => &[
            "solid.move",
            "solid.mirror",
            "solid.scale",
            "solid.split_body",
            "solid.align",
            "solid.shell",
            "selection.delete",
            "inspect.measure",
        ],
        _ if all(&|s| matches!(s, Sel::Body { .. })) => {
            &["solid.combine", "solid.move", "solid.mirror", "solid.scale", "solid.align", "selection.delete", "inspect.measure"]
        }
        [Sel::Vertex { .. }] | [Sel::Vertex { .. }, Sel::Vertex { .. }] => &["inspect.measure"],
        [Sel::SketchCurve { .. } | Sel::ExternalSketchCurve { .. }] if app.session.active_sketch.is_none() => {
            &["sketch.edit", "selection.delete", "inspect.measure"]
        }
        _ => &[],
    };
    ids.iter()
        .filter_map(|id| solidcraft_engine::find_command(id).filter(|c| c.info(&app.session).enabled).map(|c| (c.id, c.label)))
        .filter(|(id, _)| *id != "selection.delete" || !crate::delete::nothing_to_delete(app))
        .collect()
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

/// Start `id` from the bar: Align and Replace Face take the two faces in their own inputs.
fn start_context_command(app: &mut SolveApp, id: &str) {
    if id == "selection.delete" {
        crate::delete::delete_selection(app);
        return;
    }
    let bodies: Vec<Sel> = app.session.selection.iter().filter(|s| matches!(s, Sel::Body { .. })).cloned().collect();
    let pair = match (id, app.session.selection.as_slice()) {
        ("solid.align" | "solid.replace_face", [a @ Sel::Face { body, .. }, b @ Sel::Face { .. }]) => {
            Some((Sel::Body { name: body.clone() }, a.clone(), b.clone()))
        }
        _ => None,
    };
    app.start(id);
    if let (Some((body, from, to)), Some(d)) = (pair, app.dialog.as_mut()) {
        match (id, d.inputs.as_mut_slice()) {
            ("solid.align", [bodies, source, target, ..]) => {
                bodies.items = vec![body];
                source.items = vec![from];
                target.items = vec![to];
            }
            ("solid.replace_face", [source, target, ..]) => {
                source.items = vec![from];
                target.items = vec![to];
            }
            _ => {}
        }
    }
    // Combine: the first body picked is the target, the others the tools.
    if id == "solid.combine"
        && let Some(d) = app.dialog.as_mut()
        && let ([target, tools, ..], [first, rest @ ..]) = (d.inputs.as_mut_slice(), bodies.as_slice())
    {
        target.items = vec![first.clone()];
        tools.items = rest.to_vec();
    }
}

/// A button a fingertip can hit: the kit's button, at least 44 points tall.
fn touch_button(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>, style: ui_kit::Button) -> egui::Response {
    let t = solidcraft_theme::Tokens::get();
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = t.space_24 + t.space_16 + t.space_4;
        ui.spacing_mut().button_padding.x = ui.spacing().button_padding.x.max(t.space_12);
        ui_kit::button(ui, label, style)
    })
    .inner
}

/// A sheet over the top middle of the view.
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

/// The column of commands for the selection, down the left of the view: every one that fits,
/// best first, scrolling when they don't all fit; in a sketch, the selection's constraints.
pub(crate) fn show_contextual_actions(app: &mut SolveApp, ui: &mut egui::Ui, view: egui::Rect) {
    if !on(app)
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
    let mut sketch_items = if app.session.active_sketch.is_some()
        && app.session.selection.iter().all(|sel| matches!(sel, Sel::SketchCurve { .. } | Sel::SketchPoint { .. } | Sel::SketchConstraint { .. }))
    {
        crate::context_menu::sketch_constraint_items(app)
    } else {
        Vec::new()
    };
    sketch_items.sort_by_key(|item| item.id != "sketch.dimension");
    let actions = contextual_actions(app);
    if actions.is_empty() && sketch_items.is_empty() {
        return;
    }
    let t = solidcraft_theme::Tokens::get();
    let mut choice = None;
    let mut sketch_choice = None;
    Container::new(ui.ctx(), Surface::Popup)
        .area(egui::Id::unique("touch_actions"))
        .fixed_pos(egui::pos2(view.left() + t.space_8, view.top() + t.space_8))
        .pivot(egui::Align2::LEFT_TOP)
        .order(egui::Order::Foreground)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            let frame = Container::popup_frame(ui.style());
            Container::show_backing(ui, frame, |ui| {
                egui::ScrollArea::vertical().max_height((view.height() - t.space_16 * 2.0).max(t.space_24 * 3.0)).show(ui, |ui| {
                    ui.vertical(|ui| {
                        for &(id, label) in &actions {
                            let response = touch_button(ui, solidcraft_ui_text::tr_command(id, label), ui_kit::Button::Normal);
                            crate::scenario::publish_handle(&format!("touch_action:{id}"), response.rect.center());
                            if response.clicked() {
                                choice = Some(id);
                            }
                        }
                        for item in &sketch_items {
                            if touch_button(ui, solidcraft_ui_text::tr_label(&item.label), ui_kit::Button::Normal).clicked() {
                                sketch_choice = Some(item.clone());
                            }
                        }
                    });
                });
            });
        });
    if let Some(id) = choice {
        start_context_command(app, id);
    } else if let Some(item) = sketch_choice {
        let at = egui::pos2(view.center().x, view.top());
        crate::context_menu::run_item(app, &item, at);
    }
}

/// The operation a selection arrow starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionGizmoKind {
    FacePull,
    ProfileExtrude,
    EdgeBlend,
}

/// A selection arrow: where it starts and which way it points, in the world.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectionGizmo {
    pub base: Vec3,
    pub dir: Vec3,
    pub kind: SelectionGizmoKind,
}

/// The arrow for the selection while nothing else is under way: one face (along its normal at
/// the pick), one profile (along its sketch's normal), or edges of one body (along the blend's
/// growth at the first).
pub(crate) fn selection_gizmo(app: &SolveApp) -> Option<SelectionGizmo> {
    if !on(app)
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
    let sel = app.session.selection.as_slice();
    match sel {
        // One face, or several on one body (Offset Face takes them all): the first face's arrow.
        [Sel::Face { body, index, point }, rest @ ..] if rest.iter().all(|s| matches!(s, Sel::Face { body: other, .. } if other == body)) => {
            let dir = dialogs::face_handle_normal(&app.session, body, *index, *point)?;
            Some(SelectionGizmo { base: *point, dir, kind: SelectionGizmoKind::FacePull })
        }
        // One profile, or several of one sketch (Extrude takes them all): at their middle.
        [Sel::Profile { sketch, .. }, rest @ ..] if rest.iter().all(|s| matches!(s, Sel::Profile { sketch: other, .. } if other == sketch)) => {
            let ss = st.sketch(*sketch)?;
            let plane = crate::canvas::profile_plane(app, *sketch)?;
            let points: Vec<Vec3> = sel
                .iter()
                .filter_map(|s| match s {
                    Sel::Profile { index, .. } => ss.profiles.get(*index).map(|p| plane.to_world(p.region.interior_point())),
                    _ => None,
                })
                .collect();
            let first = *points.first()?;
            let base = points.iter().skip(1).fold(first, |sum, p| sum + *p) * (1.0 / points.len() as f64);
            Some(SelectionGizmo { base, dir: plane.normal(), kind: SelectionGizmoKind::ProfileExtrude })
        }
        [Sel::Edge { body, index, point }, rest @ ..] if rest.iter().all(|sel| matches!(sel, Sel::Edge { body: other, .. } if other == body)) => {
            let dir = st.body(body).and_then(|b| crate::canvas::blend_grow_dir(&b.mesh(), *index, *point))?;
            Some(SelectionGizmo { base: *point, dir, kind: SelectionGizmoKind::EdgeBlend })
        }
        _ => None,
    }
}

/// The arrow on screen: its base and its tip, a fixed 44 points along the direction (straight up
/// when the direction points through the screen, as a profile's does in a view facing its sketch).
fn selection_gizmo_screen(g: &SelectionGizmo, proj: &Proj) -> Option<(Pos2, Pos2)> {
    let a = proj.to_screen(g.base)?;
    let b = proj.to_screen(g.base + g.dir)?;
    let delta = b - a;
    let len = delta.length();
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

/// Where the arrow's value label sits: past its tip, the size of a fingertip.
fn label_rect(base: Pos2, tip: Pos2) -> egui::Rect {
    let t = solidcraft_theme::Tokens::get();
    let dir = (tip - base).normalized();
    let size = egui::vec2(t.space_24 * 3.0, t.space_24 + t.space_8);
    egui::Rect::from_center_size(tip + dir * (size.y * 0.5 + t.space_12) + egui::vec2(size.x * 0.5 * dir.x.signum(), 0.0), size)
}

/// Whether `p` is on the arrow's value label.
fn label_at(app: &SolveApp, proj: &Proj, p: Pos2) -> bool {
    selection_gizmo(app).and_then(|g| selection_gizmo_screen(&g, proj)).is_some_and(|(base, tip)| label_rect(base, tip).contains(p))
}

/// Paint the selection arrow, with its value label (0 until a drag or a typed value).
pub(crate) fn paint_selection_gizmo(app: &SolveApp, painter: &egui::Painter, proj: &Proj) {
    let Some(g) = selection_gizmo(app) else { return };
    let Some((a, tip)) = selection_gizmo_screen(&g, proj) else { return };
    let t = solidcraft_theme::Tokens::get();
    let col = t.sketch_accent;
    let label = label_rect(a, tip);
    painter.rect_filled(label, t.space_4, t.panel);
    painter.rect_stroke(label, t.space_4, egui::Stroke::new(1.0, col), egui::StrokeKind::Inside);
    painter.text(label.center(), egui::Align2::CENTER_CENTER, crate::canvas::format_len(&app.session.doc, 0.0), egui::FontId::proportional(t.font_body), t.text);
    crate::scenario::publish_handle("touch_selection_label", label.center());
    let dir = (tip - a).normalized();
    let perp = egui::vec2(-dir.y, dir.x);
    painter.line_segment([a, tip], egui::Stroke::new(2.5, col));
    let head = tip - dir * 10.0;
    painter.add(egui::Shape::convex_polygon(vec![tip, head + perp * 5.5, head - perp * 5.5], col, egui::Stroke::NONE));
    painter.circle_filled(a, 4.0, col);
    painter.circle_stroke(tip, 7.0, egui::Stroke::new(1.5, col));
    crate::scenario::publish_handle("touch_selection_arrow", tip);
}

/// Whether a press at `press` is on the selection arrow (its shaft or tip, not its base).
pub(crate) fn selection_handle_at(app: &SolveApp, proj: &Proj, press: Pos2) -> bool {
    selection_gizmo(app)
        .and_then(|g| selection_gizmo_screen(&g, proj))
        .is_some_and(|(base, tip)| dist_to_segment(press, base, tip + (tip - base).normalized() * 8.0) <= 18.0 && press.distance(base) > 6.0)
}

/// Whether a press at `p` belongs to a touch modeling handle: the arrow, its label or the body
/// triad.
pub(crate) fn handle_at(app: &SolveApp, proj: &Proj, p: Pos2) -> bool {
    selection_handle_at(app, proj, p)
        || label_at(app, proj, p)
        || sketch_label_at(app, proj, p)
        || body_triad(app).is_some_and(|t| crate::gizmo::contains_pointer(proj, &t, p))
}

/// A tap at `p` on the idle arrow or its label: start the arrow's command (Fillet for edges) and
/// open the keypad on its value, to type it instead of dragging. Returns whether it took the tap.
pub(crate) fn tap_selection_handle(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    if !(selection_handle_at(app, proj, p) || label_at(app, proj, p)) {
        return false;
    }
    let Some(g) = selection_gizmo(app) else { return false };
    let command = match g.kind {
        SelectionGizmoKind::FacePull => "solid.offset_face",
        SelectionGizmoKind::ProfileExtrude => "solid.extrude",
        SelectionGizmoKind::EdgeBlend => "solid.fillet",
    };
    app.start(command);
    app.viewport.touch_modeling.keypad_for = Some(command);
    true
}

/// A drag on a selection arrow: the command it started follows the pen along the arrow's axis,
/// measured in the projection the drag began in (the view may animate meanwhile).
pub(crate) struct SelectionPull {
    command: &'static str,
    session_uid: u64,
    gizmo: SelectionGizmo,
    projection: Proj,
    press: Pos2,
    current: Pos2,
    finished: bool,
}

/// Start the arrow's command for a drag from `press` (on the arrow) now at `current`. An edge
/// arrow pulled forward fillets, pulled back chamfers. Returns whether a drag started.
pub(crate) fn start_selection_pull(app: &mut SolveApp, proj: &Proj, press: Pos2, current: Pos2) -> bool {
    if !selection_handle_at(app, proj, press) {
        return false;
    }
    let Some(gizmo) = selection_gizmo(app) else { return false };
    let Some((base, tip)) = selection_gizmo_screen(&gizmo, proj) else { return false };
    let command = match gizmo.kind {
        SelectionGizmoKind::FacePull => "solid.offset_face",
        SelectionGizmoKind::ProfileExtrude => "solid.extrude",
        SelectionGizmoKind::EdgeBlend if (current - press).dot(tip - base) >= 0.0 => "solid.fillet",
        SelectionGizmoKind::EdgeBlend => "solid.chamfer",
    };
    app.start(command);
    app.viewport.touch_modeling.pull =
        Some(SelectionPull { command, session_uid: app.session.uid, gizmo, projection: *proj, press, current, finished: false });
    update_selection_pull(app, Some(current), false);
    true
}

/// Move the pull to `at` (`None`: where it was), writing the distance along the arrow into the
/// command's value; `finished` ends the pull, leaving the command open with its last value.
pub(crate) fn update_selection_pull(app: &mut SolveApp, at: Option<Pos2>, finished: bool) {
    let Some(mut pull) = app.viewport.touch_modeling.pull.take() else { return };
    if pull.session_uid != app.session.uid {
        return;
    }
    if let Some(at) = at.filter(|p| p.is_finite()) {
        pull.current = at;
    }
    pull.finished |= finished;
    let Some(d) = app.dialog.as_mut() else {
        // The command waits for the view to roll back to the sketch's end first.
        if app.start_after_roll.as_ref().is_some_and(|(id, _)| id == pull.command) {
            app.viewport.touch_modeling.pull = Some(pull);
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
    // Round steps for the zoom, as the window's own arrows drag: the preview keeps up with a
    // value that changes a step at a time, not every pixel.
    let step = crate::canvas::snap_step(proj.cam.half_height());
    let snapped = if step > 0.0 { (distance / step).round() * step } else { distance };
    if let Some((_, _, value)) = d.primary() {
        *value = crate::canvas::format_len_drag(&app.session.doc, snapped, step, app.preferences.length_decimals);
    }
    if !pull.finished {
        crate::tool_modifiers::set_manipulator_dragging(true);
        app.viewport.touch_modeling.pull = Some(pull);
    }
}

/// The keypad's expression while it is open.
#[cfg(test)]
pub(crate) fn keypad_text(app: &SolveApp) -> Option<&str> {
    app.viewport.touch_modeling.keypad.as_ref().map(|k| k.text.as_str())
}

/// Whether a selection pull is under way.
pub(crate) fn pulling(app: &SolveApp) -> bool {
    app.viewport.touch_modeling.pull.is_some()
}

/// Drop a pull without finishing it (the pen's contact was lost).
pub(crate) fn cancel_pull(app: &mut SolveApp) {
    if app.viewport.touch_modeling.pull.take().is_some() {
        app.start_after_roll = None;
        dialogs::cancel(app);
    }
}

/// The Move triad over selected bodies, while nothing else is under way and no sketch is open.
pub(crate) fn body_triad(app: &SolveApp) -> Option<crate::gizmo::Triad> {
    if !on(app)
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

/// The triad's id: Move's own (`canvas`), so the drag carries on in Move's triad once it opens.
pub(crate) fn body_triad_id() -> egui::Id {
    egui::Id::unique("sc_move_triad")
}

/// Draw the selected bodies' triad; a drag on a handle (from `press`, the view's press this drag)
/// starts Move and carries on in it. Returns whether Move took a drag this frame.
pub(crate) fn show_body_gizmo(
    app: &mut SolveApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    proj: &Proj,
    triad: &crate::gizmo::Triad,
    press: Option<Pos2>,
) -> bool {
    let id = body_triad_id();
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

/// The command the tool strip serves (and a pen tap on empty space applies), if the open window
/// is one of them.
fn editing_command(d: &dialogs::Dialog) -> Option<&'static str> {
    d.command().filter(|id| {
        matches!(
            *id,
            "solid.extrude"
                | "solid.offset_face"
                | "solid.fillet"
                | "solid.chamfer"
                | "solid.move"
                | "solid.revolve"
                | "solid.shell"
                | "solid.align"
                | "solid.replace_face"
                | "solid.press_pull"
                | "solid.draft"
                | "solid.combine"
        )
    })
}

/// Whether the open window's preview is shown for its current values, without an error.
fn preview_ready(app: &SolveApp, d: &dialogs::Dialog) -> bool {
    d.preview_enabled && app.preview.active && app.preview.answer() == Some(Ok(()))
}

/// A tap or click on empty space while a modeling command is open: apply it. Clicking away is
/// the confirmation, as in Shapr-style modeling; the window's own value field keeping the
/// keyboard does not stop it. Not while the window waits for a pick, while its preview has
/// refused the values (the window then shows why), or while the keypad is open. Returns whether
/// it applied.
pub(crate) fn confirm_on_background(app: &mut SolveApp) -> bool {
    if !on(app) || pulling(app) || app.viewport.touch_modeling.keypad.is_some() || app.applying.is_some() {
        return false;
    }
    let Some(d) = app.dialog.as_ref().filter(|d| commits_on_click_away(d) && !d.awaiting_pick && d.error.is_none()) else { return false };
    if matches!(app.preview.answer(), Some(Err(_))) || dialogs::apply_commands(app, d).is_err() {
        return false;
    }
    dialogs::confirm(app);
    true
}

/// Whether a click away applies the open window: any solid modeling command.
fn commits_on_click_away(d: &dialogs::Dialog) -> bool {
    editing_command(d).is_some() || d.command().is_some_and(|id| id.starts_with("solid."))
}

/// The tool strip's calculator pad: the value it edits and the expression typed.
pub(crate) struct Keypad {
    command: &'static str,
    label: &'static str,
    kind: ValueKind,
    text: String,
    /// The next key replaces the text (it still shows the value the pad opened with).
    replace: bool,
}

/// The pad's keys, row by row: digits and operators. Units follow on their own row.
const KEYPAD_ROWS: [&[&str]; 4] = [&["7", "8", "9", "÷", "("], &["4", "5", "6", "×", ")"], &["1", "2", "3", "−", "^"], &["0", ".", "+"]];

/// What a key types into the expression: operators in the expression language's spelling,
/// units with a space before them.
fn key_text(key: &str) -> &str {
    match key {
        "÷" => "/",
        "×" => "*",
        "−" => "-",
        "mm" => " mm",
        "cm" => " cm",
        "in" => " in",
        "°" => " deg",
        _ => key,
    }
}

fn edit_keypad(pad: &mut Keypad, key: &str) {
    let operator = matches!(key, "÷" | "×" | "+" | "^" | ")") || key_text(key).starts_with(' ');
    if pad.replace {
        // An operator or unit goes on from the value shown; anything else starts afresh.
        if !operator {
            pad.text.clear();
        }
        pad.replace = false;
    }
    if pad.text.len() >= 256 {
        return;
    }
    // A unit names the whole expression typed: "3/4" then "in" is three quarters of an inch.
    let unit = key_text(key).starts_with(' ');
    if unit && pad.text.trim().parse::<f64>().is_err() && !pad.text.trim().is_empty() {
        pad.text = format!("({})*1{}", pad.text.trim(), key_text(key));
    } else {
        pad.text.push_str(key_text(key));
    }
}

/// The units the pad offers for a value of `kind`.
fn keypad_units(kind: ValueKind) -> &'static [&'static str] {
    match kind {
        ValueKind::Length => &["mm", "cm", "in"],
        ValueKind::Angle => &["°"],
        _ => &[],
    }
}

/// The pad's expression evaluated, shown as it will be used, or the reason it can't be.
fn keypad_result(app: &SolveApp, pad: &Keypad) -> Result<String, String> {
    let value = crate::length_input::eval(&app.session.doc, &pad.text, pad.kind).map_err(|e| e.to_string())?;
    Ok(match pad.kind {
        ValueKind::Length => crate::length_input::shown(&app.session.doc, value),
        ValueKind::Angle => format!("{:.4}°", value.to_degrees()),
        _ => format!("{value:.4}"),
    })
}

/// The keypad's keys, its expression and its result, with Backspace, Cancel and Apply
/// (`labels`). Returns `Some(Some(text))` for Apply, `Some(None)` for Cancel.
fn keypad_ui(ui: &mut egui::Ui, pad: &mut Keypad, result: Option<&Result<String, String>>, labels: (&str, &str, &str)) -> Option<Option<String>> {
    let (apply_label, cancel_label, backspace_label) = labels;
    ui.horizontal(|ui| {
        ui_kit::text(ui, solidcraft_ui_text::tr_label(pad.label), ui_kit::Text::Inline);
        ui_kit::text(ui, pad.text.as_str(), ui_kit::Text::Inline);
    });
    let shown = match result {
        Some(Ok(shown)) => format!("= {shown}"),
        Some(Err(why)) => why.clone(),
        None => String::new(),
    };
    ui_kit::text(ui, &shown, ui_kit::Text::Inline);
    let units = keypad_units(pad.kind);
    for row in KEYPAD_ROWS.iter().copied().chain((!units.is_empty()).then_some(units)) {
        ui.horizontal(|ui| {
            for key in row {
                let response = touch_button(ui, *key, ui_kit::Button::Normal);
                crate::scenario::publish_handle(&format!("touch_key:{key}"), response.rect.center());
                if response.clicked() {
                    edit_keypad(pad, key);
                }
            }
        });
    }
    ui.horizontal(|ui| {
        if touch_button(ui, backspace_label, ui_kit::Button::Normal).clicked() {
            pad.text.pop();
            pad.replace = false;
        }
        if touch_button(ui, cancel_label, ui_kit::Button::Normal).clicked() {
            return Some(None);
        }
        let valid = matches!(result, Some(Ok(_)));
        let response = touch_button(ui, apply_label, if valid { ui_kit::Button::Primary } else { ui_kit::Button::Enabled(false) });
        crate::scenario::publish_handle("touch_accept_value", response.rect.center());
        (valid && response.clicked()).then(|| Some(pad.text.clone()))
    })
    .inner
}

/// The strip for an open Extrude, Offset Face, Fillet, Chamfer or Move: its value (a tap opens
/// the keypad), Extrude's operation, Move's Copy and Pivot, Apply and Cancel.
pub(crate) fn show_tool_controls(app: &mut SolveApp, ui: &egui::Ui, view: egui::Rect) {
    let keypad = app.viewport.touch_modeling.keypad.take();
    if !on(app) || pulling(app) || app.applying.is_some() {
        return;
    }
    let Some(d) = app.dialog.as_ref() else { return };
    let Some(command) = editing_command(d) else { return };
    let can_apply = !d.awaiting_pick
        && d.error.is_none()
        && if d.preview_enabled { preview_ready(app, d) } else { dialogs::apply_commands(app, d).is_ok() };
    let labels = (
        tr!(app, "ui.apply").to_owned(),
        tr!(app, "ui.cancel").to_owned(),
        tr!(app, "prefs.touch_backspace").to_owned(),
        tr!(app, "ui.3d_mouse_driver_auto").to_owned(),
    );
    let (apply_label, cancel_label, backspace_label, auto_label) = (&labels.0, &labels.1, &labels.2, &labels.3);
    let Some(mut d) = app.dialog.take() else { return };
    let selected = match &d.kind {
        Kind::Extrude { operation, auto_op, .. } => Some((*operation, *auto_op)),
        _ => None,
    };
    let copy = (command == "solid.move").then(|| d.extra.get("copy").and_then(serde_json::Value::as_bool).unwrap_or_default());
    let free_move = matches!(d.kind, Kind::Move { mode: crate::dialogs_move::FREE, .. });
    let mut operation_choice = None;
    let mut copy_choice = None;
    let mut pick_pivot = false;
    let mut apply = false;
    let mut cancel = false;
    let mut keypad = keypad.filter(|k| k.command == command && d.primary().is_some_and(|(label, _, _)| k.label == label));
    if app.viewport.touch_modeling.keypad_for.take_if(|c| *c == command).is_some()
        && let Some((label, kind, value)) = d.primary()
    {
        keypad = Some(Keypad { command, label, kind, text: value.clone(), replace: true });
    } else if app.start_after_roll.as_ref().is_none_or(|(id, _)| id != command) {
        app.viewport.touch_modeling.keypad_for = None;
    }
    let mut write_value = None;
    let mut close_keypad = false;
    let pad_result = keypad.as_ref().map(|pad| keypad_result(app, pad));
    touch_sheet(ui, view, "touch_tool_controls", |ui| {
        if let Some(pad) = keypad.as_mut() {
            match keypad_ui(ui, pad, pad_result.as_ref(), (apply_label, cancel_label, backspace_label)) {
                Some(Some(text)) => {
                    write_value = Some(text);
                    close_keypad = true;
                }
                Some(None) => close_keypad = true,
                None => {}
            }
            return;
        }
        ui.horizontal(|ui| {
            if let Some((label, kind, value)) = d.primary() {
                let response = touch_button(ui, format!("{}  {}", solidcraft_ui_text::tr_label(label), value), ui_kit::Button::Normal);
                crate::scenario::publish_handle("touch_value", response.rect.center());
                if response.clicked() {
                    keypad = Some(Keypad { command, label, kind, text: value.clone(), replace: true });
                }
            }
            if let Some((operation, auto)) = selected {
                let ops: Vec<&str> = dialogs::OP_LABELS.iter().map(|l| solidcraft_ui_text::tr_label(l)).collect();
                let auto_text = format!("{auto_label} ({})", ops.get(operation).copied().unwrap_or_default());
                let mut options = vec![auto_text.as_str()];
                options.extend(ops.iter().copied());
                let mut chosen = if auto { 0 } else { operation + 1 };
                let before = chosen;
                ui_kit::dropdown(ui, "touch_extrude_result", &mut chosen, &options);
                if chosen != before {
                    operation_choice = Some(chosen.checked_sub(1));
                }
            }
            if let Some(copy) = copy {
                let style = if copy { ui_kit::Button::SmallSelected } else { ui_kit::Button::Normal };
                if touch_button(ui, solidcraft_ui_text::tr_label("Copy"), style).clicked() {
                    copy_choice = Some(!copy);
                }
                if free_move {
                    pick_pivot = touch_button(ui, solidcraft_ui_text::tr_label("Pivot"), ui_kit::Button::Normal).clicked();
                }
            }
            let response = touch_button(ui, apply_label.as_str(), ui_kit::Button::Enabled(can_apply));
            crate::scenario::publish_handle("touch_apply", response.rect.center());
            apply = can_apply && response.clicked();
            cancel = touch_button(ui, cancel_label.as_str(), ui_kit::Button::Normal).clicked();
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
    app.viewport.touch_modeling.keypad = if close_keypad { None } else { keypad };
    app.dialog = Some(d);
    if cancel {
        dialogs::cancel(app);
    } else if apply {
        dialogs::confirm(app);
    }
}

/// The origin plane a pen stroke that starts on nothing sketches on: the one whose normal is most
/// along the view's direction at `p`.
pub(crate) fn default_plane(proj: &Proj, p: Pos2) -> Sel {
    let (_, dir) = proj.ray(p);
    let name = [("XY", dir.z), ("XZ", dir.y), ("YZ", dir.x)]
        .into_iter()
        .filter(|(_, d)| d.is_finite())
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .map_or("XY", |(name, _)| name);
    Sel::Plane { name: name.into(), feature: None }
}

/// A finger double-tap at `p`: sketch on the flat face under it, or else on the origin plane
/// facing the view most (a pen double-tap selects instead). Nothing while a tool or a window is
/// open. Returns whether a sketch started.
pub(crate) fn finger_double_tap(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    if app.tool.is_some() || app.dialog.is_some() || app.viewport.context_menu.is_some() || app.session.active_sketch.is_some() {
        return false;
    }
    let face = crate::viewport::pick(app, proj, p).into_iter().find_map(|hit| match hit {
        crate::viewport::Hit::Face { body, index, point } if dialogs::planar_face(&app.session, &body, index).is_some() => {
            Some(Sel::Face { body, index, point })
        }
        _ => None,
    });
    let target = face.unwrap_or_else(|| default_plane(proj, p));
    match dialogs::start_sketch(app, &target) {
        Ok(()) => true,
        Err(why) => {
            app.set_status(why, true);
            false
        }
    }
}

/// A selected sketch element's own measure: a line's length, a circle's or an arc's radius.
pub(crate) struct SketchMeasure {
    entity: String,
    ty: &'static str,
    label: &'static str,
    from: Vec3,
    to: Vec3,
    value: f64,
}

/// The measure of the one sketch line, circle or arc selected in the open sketch.
pub(crate) fn sketch_measure(app: &SolveApp) -> Option<SketchMeasure> {
    if !on(app) || app.tool.is_some() || app.dialog.is_some() || app.viewport.context_menu.is_some() {
        return None;
    }
    let sketch = app.session.active_sketch?;
    let [Sel::SketchCurve { id, .. }] = app.session.selection.as_slice() else { return None };
    let state = crate::open_meshing::shown_world(app);
    let ss = state.sketch(sketch)?;
    let curve = ss.sketch.curves.get(ss.sketch.curve_index(id)?)?;
    let at = |i: usize| ss.sketch.points.get(i).map(|p| ss.plane.to_world(p.pos));
    let entity = id.clone();
    match &curve.kind {
        solidcraft_engine::sketch::CurveKind::Line { a, b } => {
            let (from, to) = (at(*a)?, at(*b)?);
            Some(SketchMeasure { entity, ty: "length", label: "Length", from, to, value: from.dist(to) })
        }
        solidcraft_engine::sketch::CurveKind::Circle { c, r } => {
            let from = at(*c)?;
            Some(SketchMeasure { entity, ty: "radius", label: "Radius", from, to: from + ss.plane.x * *r, value: *r })
        }
        solidcraft_engine::sketch::CurveKind::Arc { c, a, .. } => {
            let (from, to) = (at(*c)?, at(*a)?);
            Some(SketchMeasure { entity, ty: "radius", label: "Radius", from, to, value: from.dist(to) })
        }
        _ => None,
    }
}

/// Where a measure is drawn: its two ends, the dimension line's two ends and the label.
fn measure_screen(m: &SketchMeasure, proj: &Proj) -> Option<(Pos2, Pos2, Pos2, Pos2, egui::Rect)> {
    let t = solidcraft_theme::Tokens::get();
    let (a, b) = (proj.to_screen(m.from)?, proj.to_screen(m.to)?);
    let along = if a.distance(b) > 0.5 { (b - a).normalized() } else { egui::vec2(1.0, 0.0) };
    let size = egui::vec2(t.space_24 * 3.5, t.space_24 + t.space_8);
    if m.ty == "length" {
        // Lines: on extension lines to the side, the label at their middle.
        let n = egui::vec2(-along.y, along.x) * (t.space_24 + t.space_8);
        let (a2, b2) = (a + n, b + n);
        Some((a, b, a2, b2, egui::Rect::from_center_size(a2 + (b2 - a2) * 0.5, size)))
    } else {
        // Circles and arcs: from the centre out to the edge, the label past it.
        Some((a, b, a, b, egui::Rect::from_center_size(b + along * (size.x * 0.5 + t.space_8), size)))
    }
}

fn sketch_label_at(app: &SolveApp, proj: &Proj, p: Pos2) -> bool {
    sketch_measure(app).and_then(|m| measure_screen(&m, proj)).is_some_and(|(.., rect)| rect.contains(p))
}

/// A line through `at` along `dir` (screen), across the view.
fn guide(painter: &egui::Painter, at: Pos2, dir: egui::Vec2, color: egui::Color32) {
    if dir.length_sq() < 1e-6 {
        return;
    }
    let reach = painter.clip_rect().size().length();
    let d = dir.normalized() * reach;
    painter.line_segment([at - d, at + d], egui::Stroke::new(1.0, color));
}

/// Paint what a selected sketch element shows in the open sketch: a line its length on
/// extension lines and a guide through it, a circle or arc its radius, a point horizontal and
/// vertical guides.
pub(crate) fn paint_sketch_widgets(app: &SolveApp, painter: &egui::Painter, proj: &Proj) {
    let t = solidcraft_theme::Tokens::get();
    let faint = t.sketch_accent.gamma_multiply(0.45);
    if let Some(m) = sketch_measure(app)
        && let Some((a, b, a2, b2, rect)) = measure_screen(&m, proj)
    {
        let stroke = egui::Stroke::new(1.0, t.sketch_accent);
        if m.ty == "length" {
            guide(painter, a, b - a, faint);
            painter.line_segment([a, a2], stroke);
            painter.line_segment([b, b2], stroke);
        }
        painter.line_segment([a2, b2], stroke);
        painter.rect_filled(rect, t.space_4, t.panel);
        painter.rect_stroke(rect, t.space_4, stroke, egui::StrokeKind::Inside);
        let text = crate::canvas::format_len(&app.session.doc, m.value);
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(t.font_body), t.text);
        crate::scenario::publish_handle("touch_sketch_measure", rect.center());
    }
    if let Some((at, plane)) = selected_sketch_point(app)
        && let Some(p) = proj.to_screen(at)
    {
        for axis in [plane.x, plane.y] {
            if let Some(q) = proj.to_screen(at + axis) {
                guide(painter, p, q - p, faint);
            }
        }
    }
}

/// The one sketch point selected in the open sketch, and its sketch's plane.
fn selected_sketch_point(app: &SolveApp) -> Option<(Vec3, cad_values::Plane)> {
    if !on(app) || app.tool.is_some() || app.dialog.is_some() {
        return None;
    }
    let sketch = app.session.active_sketch?;
    let [Sel::SketchPoint { id }] = app.session.selection.as_slice() else { return None };
    let state = crate::open_meshing::shown_world(app);
    let ss = state.sketch(sketch)?;
    let point = ss.sketch.points.get(ss.sketch.resolve_point(id)?)?;
    Some((ss.plane.to_world(point.pos), ss.plane))
}

/// A tap on a selected sketch element's measure: open the keypad to give it a dimension.
pub(crate) fn tap_sketch_label(app: &mut SolveApp, proj: &Proj, p: Pos2) -> bool {
    let Some(m) = sketch_measure(app).filter(|m| measure_screen(m, proj).is_some_and(|(.., rect)| rect.contains(p))) else { return false };
    let pad = Keypad {
        command: "sketch.dimension",
        label: m.label,
        kind: ValueKind::Length,
        text: crate::canvas::format_len(&app.session.doc, m.value),
        replace: true,
    };
    app.viewport.touch_modeling.sketch_pad = Some((pad, m.entity, m.ty));
    true
}

/// The selected point's chips beside it (Detach, Fix), and the sketch keypad while it is open.
pub(crate) fn show_sketch_widgets(app: &mut SolveApp, ui: &egui::Ui, view: egui::Rect, proj: &Proj) {
    if !on(app) {
        app.viewport.touch_modeling.sketch_pad = None;
        return;
    }
    if let Some((mut pad, entity, ty)) = app.viewport.touch_modeling.sketch_pad.take() {
        if app.session.active_sketch.is_none() || app.tool.is_some() || app.dialog.is_some() {
            return;
        }
        let labels = (tr!(app, "ui.apply").to_owned(), tr!(app, "ui.cancel").to_owned(), tr!(app, "prefs.touch_backspace").to_owned());
        let result = keypad_result(app, &pad);
        let mut outcome = None;
        touch_sheet(ui, view, "touch_sketch_keypad", |ui| {
            outcome = keypad_ui(ui, &mut pad, Some(&result), (&labels.0, &labels.1, &labels.2));
        });
        match outcome {
            Some(Some(text)) => {
                if let Err(why) = app.run("sketch.dimension", json!({ "entities": [entity], "type": ty, "value": text })) {
                    app.set_status(why, true);
                }
            }
            Some(None) => {}
            None => app.viewport.touch_modeling.sketch_pad = Some((pad, entity, ty)),
        }
        return;
    }
    let Some((at, _)) = selected_sketch_point(app) else { return };
    let Some(p) = proj.to_screen(at).filter(|p| view.contains(*p)) else { return };
    let items: Vec<_> =
        crate::context_menu::sketch_constraint_items(app).into_iter().filter(|item| matches!(item.id.as_str(), "sketch.detach_point" | "ui.fix")).collect();
    if items.is_empty() {
        return;
    }
    let t = solidcraft_theme::Tokens::get();
    let mut choice = None;
    Container::new(ui.ctx(), Surface::Popup)
        .area(egui::Id::unique("touch_point_chips"))
        .fixed_pos(p + egui::vec2(t.space_16, t.space_16))
        .order(egui::Order::Foreground)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                for item in &items {
                    let response = touch_button(ui, solidcraft_ui_text::tr_label(&item.label), ui_kit::Button::Small);
                    crate::scenario::publish_handle(&format!("touch_point_chip:{}", item.id), response.rect.center());
                    if response.clicked() {
                        choice = Some(item.clone());
                    }
                }
            });
        });
    if let Some(item) = choice {
        crate::context_menu::run_item(app, &item, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(text: &str) -> Keypad {
        Keypad { command: "solid.extrude", label: "Distance", kind: ValueKind::Length, text: text.into(), replace: true }
    }

    #[test]
    fn the_strip_and_empty_tap_serve_the_tools_the_column_starts() {
        let h = crate::scenario::Harness::new();
        for id in ["solid.extrude", "solid.revolve", "solid.shell", "solid.align", "solid.replace_face", "solid.combine", "solid.move"] {
            let d = dialogs::Dialog::for_command(&h.app, id).unwrap_or_else(|| panic!("{id} opens"));
            assert_eq!(editing_command(&d), Some(id));
        }
        let d = dialogs::Dialog::for_command(&h.app, "solid.thread");
        assert!(d.is_none_or(|d| editing_command(&d).is_none()));
    }

    #[test]
    fn the_keypad_types_an_expression_with_operators_and_units() {
        let mut p = pad("10 mm");
        edit_keypad(&mut p, "×");
        edit_keypad(&mut p, "2");
        assert_eq!(p.text, "10 mm*2", "an operator goes on from the value shown");
        let mut p = pad("10 mm");
        for key in ["(", "1", "+", "2", ")", "÷", "4", "in"] {
            edit_keypad(&mut p, key);
        }
        assert_eq!(p.text, "((1+2)/4)*1 in", "a digit starts afresh; a unit names the whole expression");
        let doc = solidcraft_engine::doc::Document::default();
        let mm = crate::length_input::eval(&doc, &p.text, ValueKind::Length).unwrap();
        assert!((mm - 19.05).abs() < 1e-6, "{mm}");
        let mut p = pad("0");
        for key in ["4", "5", "°"] {
            edit_keypad(&mut p, key);
        }
        p.kind = ValueKind::Angle;
        assert_eq!(p.text, "45 deg");
        assert_eq!(keypad_units(ValueKind::Angle), &["°"]);
    }
}
