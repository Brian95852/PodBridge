//! PodBridge 安裝畫面，做法和樣式沿用 TBHtools 的安裝程式。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod install;

use gpui_kit::component::button::*;
use gpui_kit::component::theme::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
use std::time::Duration;

enum State { Ready, Installing, Done { reboot: bool }, Failed(String) }

struct Setup {
    state: State,
    installed: Option<String>,
    dir: PathBuf,
    logo: Arc<Image>,
    /// 安裝中不讓視窗關掉
    busy: Arc<AtomicBool>,
}

impl Setup {
    fn newer_installed(&self) -> bool { self.installed.as_deref().is_some_and(|v| install::parts(v) > install::parts(install::VERSION)) }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.state = State::Installing;
        self.busy.store(true, Ordering::Relaxed);
        let dir = self.dir.clone();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { install::install(&dir) }).await;
            let _ = this.update(cx, |t, cx| {
                t.busy.store(false, Ordering::Relaxed);
                t.state = match r { Ok(reboot) => State::Done { reboot }, Err(e) => State::Failed(e) };
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    /// --installed：打開面板，不然畫面上只會多一個系統匣圖示
    fn launch(&mut self, cx: &mut Context<Self>) {
        let _ = std::process::Command::new(self.dir.join("PodBridge.exe")).arg("--installed").spawn();
        cx.quit();
    }

    fn pick_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("安裝位置".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else { return };
            let Some(mut p) = paths.pop() else { return };
            if p.file_name().is_none_or(|n| !n.eq_ignore_ascii_case("PodBridge")) { p.push("PodBridge"); }
            let _ = this.update(cx, |t, cx| { t.dir = p; cx.notify(); });
        }).detach();
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let muted = |s: String| div().text_sm().text_color(th.muted_foreground).text_center().child(s);
        let note = match &self.state {
            State::Ready => match &self.installed {
                None => muted(format!("版本 {}", install::VERSION)),
                Some(v) if self.newer_installed() => muted(format!("已安裝較新的版本 {v}")),
                Some(v) if install::parts(v) == install::parts(install::VERSION) => muted(format!("已安裝版本 {v}，重新安裝可更新或修復程式檔案")),
                Some(v) => muted(format!("已安裝版本 {v}，可更新至 {}", install::VERSION)),
            },
            State::Installing => muted("安裝中，請稍候…".into()),
            State::Done { reboot: false } => muted("安裝完成".into()),
            State::Done { reboot: true } => muted("安裝完成，部分檔案將於重新開機後更新".into()),
            State::Failed(e) => div().text_sm().text_color(th.danger).text_center().child(e.clone()),
        };
        let big = |id: &'static str, label: &str| Button::new(id).primary().label(label.to_string()).w(px(200.)).h(px(44.));
        let action = match &self.state {
            State::Ready | State::Failed(_) => {
                let label = match &self.installed {
                    _ if matches!(self.state, State::Failed(_)) => "再試一次",
                    None => "安裝",
                    Some(v) if install::parts(v) == install::parts(install::VERSION) => "重新安裝",
                    Some(_) => "更新",
                };
                big("go", label).disabled(self.newer_installed()).on_click(cx.listener(|t, _, _, cx| t.start(cx))).into_any_element()
            }
            // 跑馬燈：msiexec 安靜模式拿不到百分比
            State::Installing => div().w(px(320.)).h(px(6.)).rounded_full().bg(th.secondary).relative().overflow_hidden()
                .child(div().absolute().h_full().w(relative(0.3)).rounded_full().bg(th.primary)
                    .with_animation("busy", Animation::new(Duration::from_millis(1100)).repeat().with_easing(ease_in_out), |el, d| el.left(relative(d * 1.3 - 0.3))))
                .into_any_element(),
            State::Done { .. } => big("run", "啟動").on_click(cx.listener(|t, _, _, cx| t.launch(cx))).into_any_element(),
        };
        let step = match self.state { State::Ready => 0usize, State::Installing => 1, State::Done { .. } => 2, State::Failed(_) => 3 };
        // 已經裝過就沿用原位置
        let can_move = self.installed.is_none() && matches!(self.state, State::Ready | State::Failed(_));
        div().v_flex().size_full().bg(th.background).text_color(th.foreground)
            // 標題列併進視窗：透明、沒有分隔線，只留右上角兩顆按鈕（樣式同主程式）；整條仍可拖曳
            .child(TitleBar::new().window_controls(false).h(px(44.)).bg(transparent_black()).border_color(transparent_black())
                .child(div().flex_1())
                .child(div().h_flex().gap_1().pr(px(6.)).children([
                    ("min", "最小化", IconName::WindowMinimize, WindowControlArea::Min),
                    ("close", "關閉", IconName::WindowClose, WindowControlArea::Close),
                ].map(|(id, name, icon, area)| {
                    let (bg, fg) = if id == "close" { (th.danger, gpui_kit::white()) } else { (th.secondary_hover, th.foreground) };
                    div().id(id).role(Role::Button).aria_label(name).size(px(32.)).flex().items_center().justify_center().rounded(th.radius)
                        .occlude().window_control_area(area).hover(move |s| s.bg(bg).text_color(fg)).child(Icon::new(icon).small())
                }))))
            .child(div().v_flex().flex_1().items_center().justify_center().gap_3().px_8()
                .child(img(self.logo.clone()).size(px(88.)))
                .child(div().text_3xl().font_weight(FontWeight::BOLD).child("PodBridge"))
                .child(div().text_color(th.muted_foreground).child("將 Windows 的聲音串流到 HomePod"))
                // 換狀態（安裝中、完成、失敗）時淡入新的說明和按鈕
                .child(div().v_flex().items_center().gap_3().child(div().pt_4().min_h(px(56.)).child(note)).child(action)
                    .with_animation(("state", step), Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()), |el, d| el.opacity(d))))
            .child(div().h_flex().gap_2().items_center().px_6().pb_4()
                .child(muted(format!("安裝位置：{}", self.dir.display())))
                .when(can_move, |d| d.child(Button::new("dir").ghost().small().label("變更…").on_click(cx.listener(|t, _, _, cx| t.pick_dir(cx))))))
    }
}

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        cx.on_window_closed(|cx, _| { if cx.windows().is_empty() { cx.quit(); } }).detach();
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(600.), px(470.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("PodBridge 安裝".into()), ..TitleBar::title_bar_options() }),
            is_resizable: false,
            ..Default::default()
        };
        gpui_kit::open_window(opts, cx, |window, cx| {
            Theme::change(ThemeMode::Dark, Some(window), cx);
            Theme::update(cx, |t| {
                t.font_family = "Microsoft JhengHei UI".into();
                t.radius = px(8.);
                let accent = Hsla::from(rgb(0x3a8fe0));
                let c = &mut t.colors;
                c.background = Hsla::from(rgb(0x1e2027));
                (c.primary, c.primary_hover, c.primary_active, c.primary_foreground) = (accent, accent.opacity(0.85), accent.opacity(0.7), gpui_kit::white());
                (c.button_primary, c.button_primary_hover, c.button_primary_active, c.button_primary_foreground) = (accent, accent.opacity(0.85), accent.opacity(0.7), gpui_kit::white());
            });
            let busy = Arc::new(AtomicBool::new(false));
            let flag = busy.clone();
            window.on_window_should_close(cx, move |_, _| !flag.load(Ordering::Relaxed));
            let logo = Arc::new(Image::from_bytes(ImageFormat::Png, include_bytes!("../logo.png").to_vec()));
            cx.new(|_| Setup { state: State::Ready, installed: install::installed_version(), dir: install::folder(), logo, busy })
        }).detach_and_log_err(cx);
    });
}
