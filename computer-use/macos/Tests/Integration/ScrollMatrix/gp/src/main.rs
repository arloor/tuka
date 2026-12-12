use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc};
struct ClickPanel(Rc<Cell<[usize; 4]>>);
impl Render for ClickPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let left = self.0.clone();
        let right = left.clone();
        div()
            .id("click")
            .size_full()
            .bg(rgb(0x4488cc))
            .child("Click fixture")
            .on_click(move |ev, _, _| {
                let mut counts = left.get();
                counts[0] += 1;
                if ev.click_count() == 2 {
                    counts[1] += 1;
                }
                left.set(counts);
            })
            .on_mouse_up(MouseButton::Right, move |_, _, _| {
                let mut counts = right.get();
                counts[2] += 1;
                right.set(counts);
            })
    }
}
struct Panel(ScrollHandle);
impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("list")
            .size_full()
            .bg(rgb(0x383838))
            .text_color(rgb(0xffffff))
            .overflow_y_scroll()
            .track_scroll(&self.0)
            .on_scroll(|_, _, _| println!("wheel"))
            .children((0..600).map(|i| div().h(px(30.)).flex_none().child(format!("Row {i}"))))
    }
}
fn main() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(110));
        std::process::exit(2);
    });
    gpui_platform::application().run(|cx| {
        cx.set_activation_policy(ActivationPolicy::Accessory);
        let id = DisplayId::new(std::env::args().nth(1).unwrap().parse().unwrap());
        assert!(cx.displays().iter().any(|d| d.id() == id));
        let bounds = Bounds::centered(Some(id), size(px(400.), px(300.)), cx);
        let options = WindowOptions {
            focus: false,
            display_id: Some(id),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Strict GPUI Fixture".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        if std::env::var("CLICK_MATRIX").as_deref() == Ok("1") {
            cx.open_window(options, |_, cx| {
                cx.new(|cx| {
                    let counts = Rc::new(Cell::new([0; 4]));
                    let read = counts.clone();
                    let path = std::env::var("STATE").unwrap();
                    cx.spawn(async move |_, _| {
                        loop {
                            async_io::Timer::after(std::time::Duration::from_millis(40)).await;
                            let [l, d, r, o] = read.get();
                            let _ = std::fs::write(&path, format!("{l} {d} {r} {o}"));
                        }
                    })
                    .detach();
                    ClickPanel(counts)
                })
            })
            .detach_and_log_err(cx);
            return;
        }
        cx.open_window(options, |_, cx| {
            cx.new(|cx| {
                let handle = ScrollHandle::new();
                let tracked = handle.clone();
                let path = std::env::var("STATE").unwrap();
                cx.spawn(async move |_, _| {
                    loop {
                        async_io::Timer::after(std::time::Duration::from_millis(30)).await;
                        let y: f32 = tracked.offset().y.into();
                        let max: f32 = tracked.max_offset().y.into();
                        if max > 0. {
                            let _ = std::fs::write(&path, format!("{} {}", -y, max));
                        }
                    }
                })
                .detach();
                Panel(handle)
            })
        })
        .detach_and_log_err(cx);
    });
}
