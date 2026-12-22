use egui::{
    Align2, Area, Color32, Context, Frame, Id, Label, Order, Response, Role, Sense, Stroke,
    TextStyle, Ui, Vec2, WidgetInfo, vec2,
};
use std::time::Duration;

/// How long self-dismissing toasts stay on screen, including the fade out.
const LIFETIME: f64 = 3.5;
const FADE_OUT: f64 = 0.25;

/// Size of the icon and dismiss button. The first line of text is centered on
/// this height so that all three line up.
const GLYPH_SIZE: Vec2 = vec2(20.0, 20.0);
const MARGIN: f32 = 8.0;
const SPACING: f32 = 8.0;
const MAX_TEXT_WIDTH: f32 = 360.0;
/// Horizontal space reserved around the text for the icon, button and frame.
const CHROME_WIDTH: f32 = 80.0;
/// Toasts wait in the queue when there is less vertical space than this left.
const MIN_FREE_HEIGHT: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastLevel {
    Info,
    Success,
    Error,
}

impl ToastLevel {
    fn color(self) -> Color32 {
        match self {
            Self::Info => Color32::from_rgb(150, 200, 210),
            Self::Success => Color32::from_rgb(140, 230, 140),
            Self::Error => Color32::from_rgb(200, 90, 90),
        }
    }

    /// Paint a circled "i", check mark or exclamation mark.
    fn icon(self, ui: &mut Ui) {
        let (rect, _) = ui.allocate_exact_size(GLYPH_SIZE, Sense::hover());
        let painter = ui.painter();
        let center = rect.center();
        let stroke = Stroke::new(1.5, self.color());
        painter.circle_stroke(center, 7.0, stroke);

        let line = |from: Vec2, to: Vec2| {
            painter.line_segment([center + from, center + to], stroke);
        };
        let dot = |offset: Vec2| {
            painter.circle_filled(center + offset, 1.0, self.color());
        };
        match self {
            Self::Info => {
                dot(vec2(0.0, -3.0));
                line(vec2(0.0, -0.5), vec2(0.0, 4.0));
            }
            Self::Success => {
                line(vec2(-3.0, 0.0), vec2(-1.0, 2.5));
                line(vec2(-1.0, 2.5), vec2(3.0, -2.5));
            }
            Self::Error => {
                line(vec2(0.0, -4.0), vec2(0.0, 0.5));
                dot(vec2(0.0, 3.0));
            }
        }
    }

    /// Errors stay until dismissed so that there is time to read them.
    fn lifetime(self) -> Option<f64> {
        match self {
            Self::Info | Self::Success => Some(LIFETIME),
            Self::Error => None,
        }
    }
}

/// A single notification.
#[derive(Debug, Clone)]
pub struct Toast {
    level: ToastLevel,
    text: String,
}

impl Toast {
    fn new(level: ToastLevel, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
        }
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self::new(ToastLevel::Info, text)
    }

    pub fn success(text: impl Into<String>) -> Self {
        Self::new(ToastLevel::Success, text)
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::new(ToastLevel::Error, text)
    }
}

fn dismiss_button(ui: &mut Ui) -> Response {
    let (rect, response) = ui.allocate_exact_size(GLYPH_SIZE, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), "Dismiss"));

    let stroke = ui.style().interact(&response).fg_stroke;
    let cross = rect.shrink(6.0);
    let painter = ui.painter();
    painter.line_segment([cross.left_top(), cross.right_bottom()], stroke);
    painter.line_segment([cross.right_top(), cross.left_bottom()], stroke);
    response
}

struct Entry {
    id: u64,
    toast: Toast,
    /// Time at which the toast disappears. Unset until it is first shown, and
    /// always unset for toasts that must be dismissed by hand.
    expires: Option<f64>,
}

/// Notifications stacked upwards from the bottom left corner, oldest first.
#[derive(Default)]
pub struct Toasts {
    entries: Vec<Entry>,
    next_id: u64,
}

impl Toasts {
    pub fn add(&mut self, toast: Toast) {
        self.entries.push(Entry {
            id: self.next_id,
            toast,
            expires: None,
        });
        self.next_id += 1;
    }

    /// Display the toasts. Must be called every frame.
    pub fn show(&mut self, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        let screen = ctx.content_rect().size();
        let mut offset = MARGIN;

        self.entries.retain_mut(|entry| {
            if entry.expires.is_some_and(|expires| expires <= now) {
                return false;
            }
            // Out of space: keep the toast queued without starting its timer.
            if offset + MIN_FREE_HEIGHT > screen.y && offset > MARGIN {
                return true;
            }

            let lifetime = entry.toast.level.lifetime();
            if entry.expires.is_none() {
                entry.expires = lifetime.map(|lifetime| now + lifetime);
            }
            let opacity = entry
                .expires
                .map_or(1.0, |expires| ((expires - now) / FADE_OUT).min(1.0) as f32);

            let text_width = MAX_TEXT_WIDTH.min(screen.x - CHROME_WIDTH).max(0.0);
            let area = Area::new(Id::unique(("toast", entry.id)))
                .order(Order::Foreground)
                .anchor(Align2::LEFT_BOTTOM, vec2(MARGIN, -offset))
                .default_width(text_width + CHROME_WIDTH)
                .show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    let mut frame = Frame::popup(ui.style());
                    // The cross is smaller than the icon; even out the sides.
                    frame.inner_margin.right -= 3;
                    frame
                        .show(ui, |ui| {
                            ui.horizontal_top(|ui| {
                                entry.toast.level.icon(ui);
                                ui.vertical(|ui| {
                                    let row_height = ui.text_style_height(&TextStyle::Body);
                                    let padding = ((GLYPH_SIZE.y - row_height) / 2.0).max(0.0);
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.set_max_width(text_width);
                                    ui.add_space(padding);
                                    ui.add(Label::new(entry.toast.text.as_str()).wrap());
                                    ui.add_space(padding);
                                });
                                dismiss_button(ui).on_hover_text("Dismiss").clicked()
                            })
                            .inner
                        })
                        .inner
                });

            offset += area.response.rect.height() + SPACING;

            if area.inner {
                ctx.request_repaint();
                return false;
            }

            // Hovering restarts the timer.
            if area.response.contains_pointer() {
                entry.expires = lifetime.map(|lifetime| now + lifetime);
            }

            if let Some(expires) = entry.expires {
                // Sleep until the fade out starts, then animate it.
                let until_fade = (expires - FADE_OUT - now).max(0.0);
                ctx.request_repaint_after(Duration::from_secs_f64(until_fade));
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2};

    const SCREEN: Rect = Rect {
        min: Pos2::ZERO,
        max: pos2(800.0, 600.0),
    };

    fn frame(ctx: &Context, toasts: &mut Toasts, time: f64, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(SCREEN),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| toasts.show(ui.ctx()));
        output.textures_delta.clear();
    }

    fn rect(ctx: &Context, id: u64) -> Rect {
        ctx.memory(|m| m.area_rect(Id::unique(("toast", id))))
            .unwrap()
    }

    #[test]
    fn only_errors_persist() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.add(Toast::info("info"));
        toasts.add(Toast::success("success"));
        toasts.add(Toast::error("error"));

        frame(&ctx, &mut toasts, 0.0, vec![]);
        frame(&ctx, &mut toasts, LIFETIME - 0.1, vec![]);
        assert_eq!(toasts.entries.len(), 3);
        frame(&ctx, &mut toasts, LIFETIME + 0.1, vec![]);
        assert_eq!(toasts.entries.len(), 1);
        frame(&ctx, &mut toasts, 1000.0, vec![]);
        assert_eq!(toasts.entries[0].toast.level, ToastLevel::Error);
    }

    #[test]
    fn hovering_restarts_timer() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.add(Toast::info("info"));
        frame(&ctx, &mut toasts, 0.0, vec![]);
        frame(&ctx, &mut toasts, 0.1, vec![]);

        let pos = rect(&ctx, 0).center();
        frame(&ctx, &mut toasts, 3.0, vec![Event::PointerMoved(pos)]);
        frame(&ctx, &mut toasts, 3.1, vec![Event::PointerGone]);
        frame(&ctx, &mut toasts, LIFETIME + 1.0, vec![]);
        assert_eq!(toasts.entries.len(), 1);
        frame(&ctx, &mut toasts, LIFETIME + 3.2, vec![]);
        assert!(toasts.entries.is_empty());
    }

    #[test]
    fn long_text_wraps_and_can_be_dismissed() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        toasts.add(Toast::error("a long reason ".repeat(40)));
        toasts.add(Toast::error("unbroken/path".repeat(40)));
        for i in 0..3 {
            frame(&ctx, &mut toasts, f64::from(i) * 0.1, vec![]);
        }

        let (first, second) = (rect(&ctx, 0), rect(&ctx, 1));
        for rect in [first, second] {
            assert!(SCREEN.contains_rect(rect), "{rect:?}");
            assert!(rect.width() <= MAX_TEXT_WIDTH + CHROME_WIDTH, "{rect:?}");
            assert!(rect.height() > 60.0, "{rect:?}");
        }
        assert!(second.bottom() < first.top());

        let pos = first.right_top() + vec2(-14.0, 14.0);
        let click = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::default(),
        };
        frame(&ctx, &mut toasts, 0.3, vec![Event::PointerMoved(pos)]);
        frame(&ctx, &mut toasts, 0.4, vec![click(true)]);
        frame(&ctx, &mut toasts, 0.5, vec![click(false)]);
        assert_eq!(toasts.entries.len(), 1);
        assert_eq!(toasts.entries[0].id, 1);
    }

    #[test]
    fn overflowing_toasts_wait_for_space() {
        let ctx = Context::default();
        let mut toasts = Toasts::default();
        for _ in 0..100 {
            toasts.add(Toast::info("info"));
        }
        frame(&ctx, &mut toasts, 0.0, vec![]);
        frame(&ctx, &mut toasts, 0.1, vec![]);
        let waiting = toasts.entries.iter().filter(|e| e.expires.is_none());
        assert!(waiting.count() > 50);

        // The next batch gets its full lifetime once there is space.
        frame(&ctx, &mut toasts, LIFETIME + 1.0, vec![]);
        assert!(toasts.entries[0].expires.unwrap() > LIFETIME * 2.0);
    }
}
