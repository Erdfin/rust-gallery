use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

use crate::theme;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Prev,
    Next,
    SeekBack,
    SeekForward,
    VolumeOn,
    VolumeOff,
    Repeat,
    Close,
    Folder,
    Search,
    Grid,
    Fullscreen,
    ChevronLeft,
    ChevronRight,
    Reset,
    Image,
    Video,
    Info,
}

pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    diameter: f32,
    tooltip: &str,
    active: bool,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();

    if active {
        painter.circle_filled(rect.center(), diameter * 0.5, theme::ACCENT);
    } else if hovered {
        painter.circle_filled(
            rect.center(),
            diameter * 0.5,
            Color32::from_rgba_unmultiplied(255, 255, 255, 16),
        );
    }

    let color = if active {
        theme::BG
    } else if hovered {
        theme::TEXT
    } else {
        theme::TEXT_DIM
    };

    paint_icon(
        painter,
        rect.shrink(diameter * 0.29),
        icon,
        color,
        (diameter * 0.055).clamp(1.4, 2.1),
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

pub fn primary_button(ui: &mut Ui, text: &str, _icon: Option<Icon>) -> Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .color(theme::BG)
                .size(14.0)
                .strong(),
        )
        .fill(theme::ACCENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 40.0)),
    )
}

pub fn ghost_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(theme::TEXT).size(13.5))
            .fill(theme::PANEL_RAISED)
            .stroke(Stroke::new(1.0_f32, theme::LINE))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(0.0, 34.0)),
    )
}

pub fn pill(ui: &mut Ui, text: &str, active: bool) -> Response {
    let color = if active {
        theme::ACCENT
    } else {
        theme::TEXT_DIM
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(12.0), color);
    let width = galley.size().x + 24.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();

    let fill = if active {
        theme::ACCENT_SOFT
    } else if hovered {
        theme::CARD_HOVER
    } else {
        theme::PANEL_RAISED
    };
    painter.rect_filled(rect, CornerRadius::same(14), fill);
    if active {
        painter.rect_stroke(
            rect,
            CornerRadius::same(14),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(235, 190, 102, 95)),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(rect.center() - galley.size() * 0.5, galley, theme::TEXT_DIM);

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(text)
}

pub fn badge(painter: &egui::Painter, rect: Rect, text: &str, fill: Color32, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(10.0), color);
    let size = galley.size() + Vec2::new(12.0, 6.0);
    let badge_rect = Rect::from_min_size(
        Pos2::new(rect.right() - size.x - 8.0, rect.bottom() - size.y - 8.0),
        size,
    );
    painter.rect_filled(badge_rect, CornerRadius::same(5), fill);
    painter.galley(badge_rect.center() - galley.size() * 0.5, galley, color);
}

pub struct SeekBarOutput {
    pub target: Option<f64>,
}

pub fn seek_bar(ui: &mut Ui, width: f32, position: f64, duration: f64) -> SeekBarOutput {
    let height = 28.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
    let enabled = duration > 0.05;
    let hovered = response.hovered();
    let painter = ui.painter();
    let track = Rect::from_min_max(
        Pos2::new(rect.left(), rect.center().y - 2.0),
        Pos2::new(rect.right(), rect.center().y + 2.0),
    );

    painter.rect_filled(track, CornerRadius::same(2), theme::LINE);

    if !enabled {
        return SeekBarOutput { target: None };
    }

    let mut fraction = (position / duration).clamp(0.0, 1.0) as f32;
    let pointer_fraction = response
        .interact_pointer_pos()
        .map(|pos| ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0));
    let dragging = response.dragged() || response.drag_started();
    let preview = if dragging {
        pointer_fraction.or(Some(fraction))
    } else if hovered {
        pointer_fraction
    } else {
        None
    };

    if dragging {
        if let Some(value) = pointer_fraction {
            fraction = value;
        }
    }

    let fill = Rect::from_min_max(
        track.left_top(),
        Pos2::new(track.left() + track.width() * fraction, track.bottom()),
    );
    painter.rect_filled(fill, CornerRadius::same(2), theme::ACCENT);

    if let Some(preview) = preview {
        if dragging {
            let x = track.left() + track.width() * preview;
            painter.circle_filled(Pos2::new(x, track.center().y), 6.0, Color32::WHITE);
        }
    }

    let handle_x = track.left() + track.width() * fraction;
    painter.circle_filled(Pos2::new(handle_x, track.center().y), 5.0, theme::ACCENT);
    if hovered || dragging {
        painter.circle_stroke(
            Pos2::new(handle_x, track.center().y),
            8.0,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(235, 190, 102, 80)),
        );
    }

    let target = if response.drag_stopped() {
        pointer_fraction.map(|value| value as f64 * duration)
    } else if response.clicked() {
        pointer_fraction.map(|value| value as f64 * duration)
    } else {
        None
    };

    SeekBarOutput { target }
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32, width: f32) {
    let stroke = Stroke::new(width, color);
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();

    match icon {
        Icon::Play => {
            let points = vec![
                Pos2::new(rect.left() + w * 0.22, rect.top() + h * 0.14),
                Pos2::new(rect.left() + w * 0.22, rect.bottom() - h * 0.14),
                Pos2::new(rect.right() - w * 0.1, c.y),
            ];
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        Icon::Pause => {
            let bar_w = w * 0.22;
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(rect.left() + w * 0.2, rect.top() + h * 0.14),
                    Vec2::new(bar_w, h * 0.72),
                ),
                CornerRadius::same(2),
                color,
            );
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(rect.left() + w * 0.58, rect.top() + h * 0.14),
                    Vec2::new(bar_w, h * 0.72),
                ),
                CornerRadius::same(2),
                color,
            );
        }
        Icon::Prev | Icon::Next => {
            let direction = if icon == Icon::Prev { -1.0 } else { 1.0 };
            let points = if direction < 0.0 {
                vec![
                    Pos2::new(rect.left() + w * 0.5, rect.top() + h * 0.18),
                    Pos2::new(rect.left() + w * 0.5, rect.bottom() - h * 0.18),
                    Pos2::new(rect.left() + w * 0.12, c.y),
                ]
            } else {
                vec![
                    Pos2::new(rect.right() - w * 0.5, rect.top() + h * 0.18),
                    Pos2::new(rect.right() - w * 0.5, rect.bottom() - h * 0.18),
                    Pos2::new(rect.right() - w * 0.12, c.y),
                ]
            };
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
            let x = if direction < 0.0 {
                rect.left() + w * 0.82
            } else {
                rect.left() + w * 0.18
            };
            painter.line_segment(
                [
                    Pos2::new(x, rect.top() + h * 0.18),
                    Pos2::new(x, rect.bottom() - h * 0.18),
                ],
                Stroke::new(width * 1.5, color),
            );
        }
        Icon::SeekBack | Icon::SeekForward => {
            let direction = if icon == Icon::SeekBack { -1.0 } else { 1.0 };
            let radius = w * 0.33;
            let center = Pos2::new(c.x, c.y + h * 0.04);
            let start = if direction < 0.0 { -0.8 } else { 0.8 };
            let sweep = 4.1;
            let mut points = Vec::new();
            for i in 0..18 {
                let t = i as f32 / 17.0;
                let angle = start + direction * sweep * t;
                points.push(Pos2::new(
                    center.x + radius * angle.cos(),
                    center.y + radius * angle.sin(),
                ));
            }
            painter.add(Shape::line(points, stroke));
            let end_angle = start + direction * sweep;
            let tip = Pos2::new(
                center.x + radius * end_angle.cos(),
                center.y + radius * end_angle.sin(),
            );
            let tangent = if direction < 0.0 {
                Vec2::new(-end_angle.sin(), end_angle.cos())
            } else {
                Vec2::new(end_angle.sin(), -end_angle.cos())
            };
            let tangent = tangent.normalized();
            let normal = Vec2::new(-tangent.y, tangent.x);
            painter.add(Shape::convex_polygon(
                vec![
                    tip + tangent * 4.2,
                    tip - tangent * 1.3 + normal * 3.5,
                    tip - tangent * 1.3 - normal * 3.5,
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::VolumeOn | Icon::VolumeOff => {
            let body = vec![
                Pos2::new(rect.left() + w * 0.12, c.y - h * 0.13),
                Pos2::new(rect.left() + w * 0.30, c.y - h * 0.13),
                Pos2::new(rect.left() + w * 0.52, c.y - h * 0.34),
                Pos2::new(rect.left() + w * 0.52, c.y + h * 0.34),
                Pos2::new(rect.left() + w * 0.30, c.y + h * 0.13),
                Pos2::new(rect.left() + w * 0.12, c.y + h * 0.13),
            ];
            painter.add(Shape::convex_polygon(body, color, Stroke::NONE));
            if icon == Icon::VolumeOn {
                for (radius, alpha) in [(w * 0.18, 210), (w * 0.31, 125)] {
                    let mut points = Vec::new();
                    for i in 0..12 {
                        let t = i as f32 / 11.0;
                        let angle = -0.62 + 1.24 * t;
                        points.push(Pos2::new(
                            rect.left() + w * 0.52 + radius * angle.cos(),
                            c.y + radius * angle.sin(),
                        ));
                    }
                    painter.add(Shape::line(
                        points,
                        Stroke::new(width * 1.15, color.gamma_multiply(alpha as f32 / 255.0)),
                    ));
                }
            } else {
                painter.line_segment(
                    [
                        Pos2::new(rect.left() + w * 0.66, c.y - h * 0.17),
                        Pos2::new(rect.left() + w * 0.92, c.y + h * 0.17),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        Pos2::new(rect.left() + w * 0.92, c.y - h * 0.17),
                        Pos2::new(rect.left() + w * 0.66, c.y + h * 0.17),
                    ],
                    stroke,
                );
            }
        }
        Icon::Repeat => {
            let r = w * 0.31;
            let center = c;
            let mut top = Vec::new();
            for i in 0..13 {
                let t = i as f32 / 12.0;
                let angle = std::f32::consts::PI + t * std::f32::consts::PI * 0.8;
                top.push(Pos2::new(
                    center.x + r * angle.cos(),
                    center.y + r * angle.sin(),
                ));
            }
            painter.add(Shape::line(top.clone(), stroke));
            let end = *top.last().unwrap();
            painter.add(Shape::convex_polygon(
                vec![
                    end + Vec2::new(-1.0, -6.0),
                    end + Vec2::new(6.0, 0.0),
                    end + Vec2::new(-2.0, 3.0),
                ],
                color,
                Stroke::NONE,
            ));
            let mut bottom = Vec::new();
            for i in 0..13 {
                let t = i as f32 / 12.0;
                let angle = t * std::f32::consts::PI * 0.8;
                bottom.push(Pos2::new(
                    center.x + r * angle.cos(),
                    center.y + r * angle.sin(),
                ));
            }
            painter.add(Shape::line(bottom.clone(), stroke));
            let start = *bottom.last().unwrap();
            painter.add(Shape::convex_polygon(
                vec![
                    start + Vec2::new(1.0, 6.0),
                    start + Vec2::new(-6.0, 0.0),
                    start + Vec2::new(2.0, -3.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Close => {
            painter.line_segment(
                [
                    Pos2::new(rect.left() + w * 0.18, rect.top() + h * 0.18),
                    Pos2::new(rect.right() - w * 0.18, rect.bottom() - h * 0.18),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(rect.right() - w * 0.18, rect.top() + h * 0.18),
                    Pos2::new(rect.left() + w * 0.18, rect.bottom() - h * 0.18),
                ],
                stroke,
            );
        }
        Icon::Folder => {
            let body = Rect::from_min_max(
                Pos2::new(rect.left() + w * 0.08, rect.top() + h * 0.27),
                Pos2::new(rect.right() - w * 0.08, rect.bottom() - h * 0.16),
            );
            let tab = Rect::from_min_max(
                Pos2::new(body.left() + w * 0.05, body.top() - h * 0.12),
                Pos2::new(body.left() + w * 0.45, body.top() + h * 0.06),
            );
            painter.rect_filled(tab, CornerRadius::same(2), color);
            painter.rect_filled(body, CornerRadius::same(3), color);
        }
        Icon::Search => {
            painter.circle_stroke(c - Vec2::new(w * 0.06, h * 0.06), w * 0.26, stroke);
            painter.line_segment(
                [
                    c + Vec2::new(w * 0.14, h * 0.14),
                    c + Vec2::new(w * 0.34, h * 0.34),
                ],
                Stroke::new(width * 1.4, color),
            );
        }
        Icon::Grid => {
            let gap = w * 0.08;
            let size = (w - gap) * 0.5;
            for row in 0..2 {
                for col in 0..2 {
                    let min = Pos2::new(
                        rect.left() + col as f32 * (size + gap),
                        rect.top() + row as f32 * (size + gap),
                    );
                    painter.rect_filled(
                        Rect::from_min_size(min, Vec2::splat(size)),
                        CornerRadius::same(2),
                        color,
                    );
                }
            }
        }
        Icon::Fullscreen => {
            let arm = w * 0.28;
            let inset = w * 0.16;
            let tl = Pos2::new(rect.left() + inset, rect.top() + inset);
            let tr = Pos2::new(rect.right() - inset, rect.top() + inset);
            let bl = Pos2::new(rect.left() + inset, rect.bottom() - inset);
            let br = Pos2::new(rect.right() - inset, rect.bottom() - inset);
            painter.line_segment([tl, tl + Vec2::new(arm, 0.0)], stroke);
            painter.line_segment([tl, tl + Vec2::new(0.0, arm)], stroke);
            painter.line_segment([tr, tr - Vec2::new(arm, 0.0)], stroke);
            painter.line_segment([tr, tr + Vec2::new(0.0, arm)], stroke);
            painter.line_segment([bl, bl + Vec2::new(arm, 0.0)], stroke);
            painter.line_segment([bl, bl - Vec2::new(0.0, arm)], stroke);
            painter.line_segment([br, br - Vec2::new(arm, 0.0)], stroke);
            painter.line_segment([br, br - Vec2::new(0.0, arm)], stroke);
        }
        Icon::ChevronLeft | Icon::ChevronRight => {
            let direction = if icon == Icon::ChevronLeft { -1.0 } else { 1.0 };
            let center = c;
            let mut points = Vec::new();
            for i in 0..3 {
                let t = i as f32;
                points.push(Pos2::new(
                    center.x - direction * w * 0.08 + direction * t * w * 0.14,
                    center.y - h * 0.22 + t * h * 0.22,
                ));
            }
            for i in 0..3 {
                let t = i as f32;
                points.push(Pos2::new(
                    center.x + direction * w * 0.2 - direction * t * w * 0.14,
                    center.y + t * h * 0.22,
                ));
            }
            painter.add(Shape::line(points, stroke));
        }
        Icon::Reset => {
            painter.circle_stroke(c, w * 0.33, stroke);
            painter.line_segment(
                [
                    c + Vec2::new(-w * 0.36, -h * 0.1),
                    c + Vec2::new(-w * 0.36, -h * 0.38),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    c + Vec2::new(-w * 0.36, -h * 0.1),
                    c + Vec2::new(-w * 0.08, -h * 0.1),
                ],
                stroke,
            );
        }
        Icon::Image => {
            let body = rect.shrink(w * 0.12);
            painter.rect_stroke(
                body,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(
                Pos2::new(body.left() + w * 0.12, body.top() + h * 0.13),
                w * 0.055,
                color,
            );
            painter.add(Shape::convex_polygon(
                vec![
                    Pos2::new(body.left() + w * 0.04, body.bottom() - h * 0.04),
                    Pos2::new(body.left() + w * 0.34, body.top() + h * 0.38),
                    Pos2::new(body.right() - w * 0.04, body.bottom() - h * 0.04),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Video => {
            let body = Rect::from_min_max(
                Pos2::new(rect.left() + w * 0.08, rect.top() + h * 0.2),
                Pos2::new(rect.left() + w * 0.7, rect.bottom() - h * 0.2),
            );
            painter.rect_filled(body, CornerRadius::same(2), color);
            painter.add(Shape::convex_polygon(
                vec![
                    Pos2::new(body.right(), c.y - h * 0.13),
                    Pos2::new(rect.right() - w * 0.08, c.y - h * 0.27),
                    Pos2::new(rect.right() - w * 0.08, c.y + h * 0.27),
                    Pos2::new(body.right(), c.y + h * 0.13),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Info => {
            painter.circle_stroke(c, w * 0.36, stroke);
            painter.circle_filled(Pos2::new(c.x, c.y - h * 0.16), width * 0.9, color);
            painter.line_segment(
                [
                    Pos2::new(c.x, c.y - h * 0.02),
                    Pos2::new(c.x, c.y + h * 0.2),
                ],
                stroke,
            );
        }
    }
}
