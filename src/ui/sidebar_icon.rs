use eframe::egui::{
    Button, CursorIcon, Rect, Response, Role, Shape, Stroke, StrokeKind, Ui, WidgetInfo, vec2,
};

pub(super) const ACTION_WIDTH: f32 = 22.0;

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Explorer,
    Search,
    Git,
    NewFile,
    NewFolder,
    Refresh,
    CollapseAll,
}

impl Icon {
    pub(super) fn button(self, ui: &mut Ui, selected: Option<bool>) -> Response {
        let (label, tooltip) = match self {
            Self::Explorer => ("Explorer", "Explorer"),
            Self::Search => ("Search", "Search workspace (Ctrl+Shift+F)"),
            Self::Git => ("Source Control", "Source Control"),
            Self::NewFile => ("New File", "New File"),
            Self::NewFolder => ("New Folder", "New Folder"),
            Self::Refresh => ("Refresh Explorer", "Refresh Explorer"),
            Self::CollapseAll => ("Collapse All", "Collapse All"),
        };
        let button = match selected {
            Some(active) => Button::selectable(active, "").min_size(vec2(32.0, 26.0)),
            None => Button::new("")
                .frame_when_inactive(false)
                .min_size(vec2(ACTION_WIDTH, 22.0)),
        };
        let response = ui
            .add(button)
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tooltip);
        response.widget_info(|| match selected {
            Some(active) => WidgetInfo::selected(Role::Button, ui.is_enabled(), active, label),
            None => WidgetInfo::labeled(Role::Button, ui.is_enabled(), label),
        });

        let scale = if selected.is_some() { 1.05 } else { 0.87 };
        let point = |x, y| response.rect.center() + scale * vec2(x, y);
        let painter = ui.painter();
        let stroke = Stroke::new(1.3, ui.style().interact(&response).fg_stroke.color);
        let line = |points: &[(f32, f32)]| {
            painter.add(Shape::line(
                points.iter().map(|&(x, y)| point(x, y)).collect(),
                stroke,
            ));
        };
        let plus = |x, y| {
            line(&[(x - 2.5, y), (x + 2.5, y)]);
            line(&[(x, y - 2.5), (x, y + 2.5)]);
        };
        let page = || {
            line(&[
                (-5.0, 7.0),
                (-5.0, -7.0),
                (1.0, -7.0),
                (5.0, -3.0),
                (5.0, 7.0),
                (-5.0, 7.0),
            ]);
            line(&[(1.0, -7.0), (1.0, -3.0), (5.0, -3.0)]);
        };
        match self {
            Self::Explorer => {
                line(&[(-7.0, -4.0), (-7.0, 9.0), (3.0, 9.0)]);
                page();
            }
            Self::Search => {
                painter.circle_stroke(point(-1.4, -1.4), 5.0 * scale, stroke);
                line(&[(2.3, 2.3), (7.0, 7.0)]);
            }
            Self::Git => {
                line(&[(-3.8, -3.2), (-3.8, 3.8)]);
                line(&[(-3.8, 2.5), (2.0, 2.5), (5.0, 0.0), (5.0, -1.6)]);
                for (x, y) in [(-3.8, -5.4), (-3.8, 6.0), (5.0, -3.7)] {
                    painter.circle_stroke(point(x, y), 2.0 * scale, stroke);
                }
            }
            Self::NewFile => {
                page();
                plus(0.0, 2.0);
            }
            Self::NewFolder => {
                line(&[
                    (-7.0, 5.5),
                    (-7.0, -5.0),
                    (-2.0, -5.0),
                    (0.0, -2.5),
                    (7.0, -2.5),
                    (7.0, 5.5),
                    (-7.0, 5.5),
                ]);
                plus(1.0, 1.5);
            }
            Self::Refresh => {
                painter.add(Shape::line(
                    (0..=14)
                        .map(|step| {
                            let angle = (20.0_f32 + 290.0 * step as f32 / 14.0).to_radians();
                            point(6.0 * angle.cos(), 6.0 * angle.sin())
                        })
                        .collect(),
                    stroke,
                ));
                line(&[(3.8, -8.0), (3.8, -4.6), (0.5, -4.6)]);
            }
            Self::CollapseAll => {
                line(&[(-4.0, -7.0), (7.0, -7.0), (7.0, 4.0)]);
                painter.rect_stroke(
                    Rect::from_min_max(point(-6.5, -4.5), point(4.5, 6.5)),
                    1.0,
                    stroke,
                    StrokeKind::Middle,
                );
                line(&[(-3.5, 1.0), (1.5, 1.0)]);
            }
        }
        response
    }
}
