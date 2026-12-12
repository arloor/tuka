use gpui::{prelude::*, *};
struct Panel(bool);
impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x383838))
            .text_color(rgb(0xffffff))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("switch")
                    .role(Role::Switch)
                    .aria_label("Probe switch")
                    .aria_toggled(if self.0 {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .h(px(60.))
                    .child(if self.0 { "On" } else { "Off" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.0 = !this.0;
                        println!("toggle {}", this.0);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("list")
                    .h(px(180.))
                    .overflow_y_scroll()
                    .on_scroll(|_, _, _| println!("wheel"))
                    .children((0..50).map(|i| div().h(px(30.)).child(format!("Row {i}")))),
            )
    }
}
fn main() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(12));
        std::process::exit(2);
    });
    gpui_platform::application().run(|cx| {
        cx.set_activation_policy(ActivationPolicy::Accessory);
        let id = DisplayId::new(std::env::args().nth(1).unwrap().parse().unwrap());
        assert!(cx.displays().iter().any(|d| d.id() == id));
        let bounds = Bounds::centered(Some(id), size(px(400.), px(300.)), cx);
        cx.open_window(
            WindowOptions {
                focus: false,
                display_id: Some(id),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Strict GPUI Fixture".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Panel(false)),
        )
        .detach_and_log_err(cx);
    });
}
