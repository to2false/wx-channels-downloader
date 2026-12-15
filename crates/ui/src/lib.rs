mod art;
mod cache;
mod discovery;
mod tasks;
mod updates;

use channels_core::{
    Backend, ClearFinished, Command, Filter, ProxyState, Query, Snapshot, StartMode,
};
use nsh_core::{
    element::{ImageSrc, desktop as desk},
    prelude::*,
};
use std::path::PathBuf;
use tokio::sync::{mpsc, watch};

const BG: AdaptiveColor = AdaptiveColor::rgb(0xffffff, 0x1d1e21);
const SIDE: AdaptiveColor = AdaptiveColor::rgb(0xf6f6f8, 0x25262b);
const INK: AdaptiveColor = AdaptiveColor::rgb(0x202229, 0xf4f4f6);
const MUTED: AdaptiveColor = AdaptiveColor::rgb(0x676d79, 0xacb0bd);
const LINE: AdaptiveColor = AdaptiveColor::rgb(0xe8e8ed, 0x393a40);
const SELECT: AdaptiveColor = AdaptiveColor::rgb(0xffe6d6, 0x533428);
const ACCENT: AdaptiveColor = AdaptiveColor::rgb(0xbb4318, 0xff9967);
const GREEN: AdaptiveColor = AdaptiveColor::rgb(0x158558, 0x4ad19b);

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Tasks(Filter),
    Discovery,
    Service,
    Log,
}

#[derive(Clone, Copy)]
struct Ui {
    send: Stored<mpsc::UnboundedSender<Command>>,
    state: Signal<Snapshot>,
    screen: Signal<Screen>,
    dir: Stored<PathBuf>,
    port: u16,
    adding: Signal<bool>,
    clearing: Signal<Option<ClearFinished>>,
    selected: Signal<Vec<String>>,
    draft: Signal<String>,
    alert: Signal<String>,
    confirm: Signal<Option<updates::Confirm>>,
}

impl Ui {
    fn dispatch(self, cmd: Command) {
        if matches!(cmd, Command::Query(_)) {
            self.clearing.set(None);
        }
        if matches!(
            cmd,
            Command::Create(_)
                | Command::ChooseBackend(_)
                | Command::Apply(..)
                | Command::ClearFinished(_)
                | Command::DownloadVideos(_)
                | Command::Start(_)
                | Command::Stop
                | Command::RestoreNetwork
                | Command::EnableProxy
                | Command::Rollback
        ) {
            if self.state.with(|s| s.busy) {
                return;
            }
            self.state.update(|s| s.busy = true);
        }
        self.alert.set(String::new());
        if self.send.with(|tx| tx.send(cmd)).is_err() {
            self.alert.set("引擎管理线程已停止，请重新打开应用".into());
        }
    }

    fn go(self, screen: Screen) {
        self.confirm.set(None);
        self.clearing.set(None);
        self.screen.set(screen);
        self.adding.set(false);
        if screen == Screen::Discovery {
            self.dispatch(Command::Discover);
        }
        if let Screen::Tasks(filter) = screen {
            self.dispatch(Command::Query(Query { filter, page: 1 }));
        }
    }

    fn quit(self) {
        if self.send.with(|tx| tx.send(Command::Quit)).is_err() {
            desk::quit();
        }
    }

    fn open_log(self) {
        spawn(async move {
            if let Err(error) = open_path(self.dir.get().join("engine.log")).await {
                self.alert.set(error);
            }
        });
    }
}

fn bind_window(ui: Ui) {
    let window = stored(desk::current_window());
    let show = move || window.get().focus();
    desk::on_reopen(show);
    window.get().on_close_press(move |_| window.get().hide());
    let proxy = computed(move || ui.state.with(|s| s.proxy.clone()));
    effect(move || {
        let (label, action) = match proxy.get() {
            ProxyState::Inactive => ("系统代理未接管", "系统代理未接管"),
            ProxyState::Active { .. } => ("系统代理已开启", "关闭系统代理"),
            ProxyState::Pending => ("系统代理待恢复", "恢复网络设置"),
        };
        desk::set_tray(
            desk::tray()
                .icon(ImageSrc::svg_markup(art::TRAY))
                .tooltip(format!("视频号下载器 · {label}"))
                .on_click(move |_| show())
                .menu([
                    desk::MenuItem::new("显示下载任务").on_select(move || {
                        show();
                        ui.go(Screen::Tasks(Filter::All));
                    }),
                    desk::MenuItem::new("服务管理").on_select(move || {
                        show();
                        ui.go(Screen::Service);
                    }),
                    desk::MenuItem::new(action)
                        .disabled(matches!(proxy.get(), ProxyState::Inactive))
                        .on_select(move || {
                            show();
                            ui.go(Screen::Service);
                            ui.dispatch(Command::RestoreNetwork);
                        }),
                    desk::MenuItem::separator(),
                    desk::MenuItem::new("退出视频号下载器").on_select(move || ui.quit()),
                ]),
        );
    });
}

pub fn window(
    tx: mpsc::UnboundedSender<Command>,
    mut updates: watch::Receiver<Snapshot>,
    dir: PathBuf,
    port: u16,
) -> impl IntoElement {
    let ui = Ui {
        send: stored(tx),
        state: signal(Snapshot::default()),
        screen: signal(Screen::Tasks(Filter::All)),
        dir: stored(dir),
        port,
        adding: signal(false),
        clearing: signal(None),
        selected: signal(Vec::new()),
        draft: signal(String::new()),
        alert: signal(String::new()),
        confirm: signal(None),
    };
    spawn(async move {
        while updates.changed().await.is_ok() {
            let next = updates.borrow_and_update().clone();
            if next.quit {
                desk::quit();
                return;
            }
            if next.created != ui.state.with(|s| s.created) {
                ui.draft.set(String::new());
                ui.adding.set(false);
                ui.screen.set(Screen::Tasks(Filter::All));
            }
            if next.backend != ui.state.with(|s| s.backend) {
                ui.selected.set(Vec::new());
                ui.adding.set(false);
                ui.clearing.set(None);
            }
            if next.backend == Backend::Go && next.service.is_none() {
                ui.clearing.set(None);
            }
            if !ui.selected.with(Vec::is_empty) && ui.state.with(|s| s.discovery != next.discovery)
            {
                ui.selected.update(|ids| {
                    ids.retain(|id| {
                        next.discovery
                            .videos
                            .iter()
                            .any(|v| v.id == *id && v.available && !v.submitted)
                    })
                });
            }
            ui.state.set(next);
        }
    });
    desk::on_quit_request(move || ui.quit());
    desk::window()
        .id("main")
        .title("视频号下载器")
        .default_size(size(px(980.), px(650.)))
        .attributes({
            let mut a = nsh_core::desktop::WindowAttributes::default();
            a.close_on_press = Some(false);
            a.min_size = Some(Some(size(px(780.), px(520.))));
            a
        })
        .content(move || {
            bind_window(ui);
            layout(ui)
        })
}

fn button(label: &'static str, primary: bool, action: impl Fn() + 'static) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_center()
        .h(px(32.))
        .px_3()
        .rounded(px(8.))
        .bg(if primary {
            AdaptiveColor::rgb(0xd95320, 0xc44719)
        } else {
            SIDE
        })
        .hover(|s| s.opacity(0.82))
        .active(|s| s.opacity(0.6))
        .label(label)
        .on_press(action)
        .child(
            text(label)
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if primary {
                    AdaptiveColor::rgb(0xffffff, 0xffffff)
                } else {
                    INK
                }),
        )
}

fn layout(ui: Ui) -> View {
    view()
        .flex_1()
        .flex_row()
        .bg(BG)
        .text_color(INK)
        .child(sidebar(ui))
        .child(
            view()
                .flex_1()
                .px_6()
                .py_5()
                .gap_4()
                .child(dynamic(move || {
                    let message = ui.alert.get();
                    let message = if message.is_empty() {
                        ui.state.with(|s| s.notice.clone().unwrap_or_default())
                    } else {
                        message
                    };
                    let mut row = view();
                    if !message.is_empty() {
                        row = row
                            .flex_row()
                            .items_center()
                            .p_2()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(SELECT)
                            .child(text(message).flex_1().text_size(px(13.)).text_color(ACCENT))
                            .child(button("关闭", false, move || {
                                ui.alert.set(String::new());
                                ui.dispatch(Command::Query(ui.state.with(|s| s.query)));
                            }));
                    }
                    row
                }))
                .child(dynamic(move || match ui.screen.get() {
                    Screen::Tasks(filter) => tasks::list(ui, filter),
                    Screen::Discovery => discovery::list(ui),
                    Screen::Service => service(ui),
                    Screen::Log => log(ui),
                })),
        )
}

fn sidebar(ui: Ui) -> View {
    let mut side = view()
        .w(px(206.))
        .bg(SIDE)
        .border_r_1()
        .border_color(LINE)
        .px_3()
        .py_5()
        .gap_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .px_2()
                .pb_5()
                .child(svg(ImageSrc::svg_markup(art::LOGO)).w(px(34.)).h(px(34.)))
                .child(
                    text("视频号下载器")
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(17.)),
                ),
        );
    for (i, (screen, title, path)) in [
        (
            Screen::Tasks(Filter::All),
            "全部任务",
            "M3 4h18v16H3zM3 14h5l2 3h4l2-3h5",
        ),
        (
            Screen::Tasks(Filter::Active),
            "下载中",
            "M12 3v13M6 10l6 6 6-6M4 17v3h16v-3",
        ),
        (
            Screen::Tasks(Filter::Paused),
            "已暂停",
            "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M10 9v6m4-6v6",
        ),
        (
            Screen::Tasks(Filter::Finished),
            "已完成",
            "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M8 12l3 3 5-6",
        ),
        (
            Screen::Tasks(Filter::Failed),
            "失败与取消",
            "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M12 7v6m0 3v.2",
        ),
        (
            Screen::Discovery,
            "已发现视频",
            "M3 4h18v16H3zM10 8l6 4-6 4Z",
        ),
        (
            Screen::Service,
            "服务管理",
            "M3 4h18v6H3zM3 14h18v6H3zM7 7h1M7 17h1",
        ),
        (Screen::Log, "运行日志", "M5 3h14v18H5zM9 8h6M9 12h6M9 16h3"),
    ]
    .into_iter()
    .enumerate()
    {
        if i == 5 {
            side = side.child(view().my_3().mx_2().h(px(1.)).bg(LINE));
        }
        side = side.child(dynamic(move || {
            let active = ui.screen.get() == screen;
            let mut item = view()
                .flex_row()
                .items_center()
                .h(px(38.))
                .px_3()
                .gap_3()
                .rounded(px(9.))
                .bg(if active { SELECT } else { SIDE })
                .hover(|s| s.opacity(0.72))
                .on_press(move || ui.go(screen))
                .child(art::icon(path, active))
                .child(
                    text(title)
                        .flex_1()
                        .text_size(px(14.))
                        .text_color(if active { ACCENT } else { INK }),
                );
            if i < 5 {
                item = item.child(
                    text(move || {
                        ui.state.with(|s| {
                            if s.backend==Backend::Native || s.service.is_some() {
                                s.page.counts[i].to_string()
                            } else {
                                String::new()
                            }
                        })
                    })
                    .text_size(px(12.))
                    .text_color(MUTED),
                );
            } else if screen == Screen::Discovery {
                item=item.child(text(move ||ui.state.with(|s|s.discovery.videos.len().to_string())).text_size(px(12.)).text_color(ACCENT));
            } else if screen == Screen::Service && ui.state.with(|s| {
                matches!((&s.engine.installed, &s.engine.latest), (Some(current), Some(latest)) if latest > current)
            }) {
                item = item.child(text("新版本").text_color(ACCENT).text_size(px(12.)));
            }
            item
        }));
    }
    side.child(view().flex_1()).child(
        view()
            .flex_row()
            .gap_2()
            .items_center()
            .p_3()
            .on_press(move || ui.go(Screen::Service))
            .child(view().w(px(8.)).h(px(8.)).rounded_full().bg(move || {
                ui.state
                    .with(|s| if s.service.is_some() { GREEN } else { MUTED })
            }))
            .child(
                text(move || {
                    ui.state.with(|s| {
                        match (s.busy, &s.service, s.owned) {
                            (true, _, _) => "正在处理…",
                            (_, None, _) if s.backend == Backend::Native => "内置下载可用",
                            (_, None, _) => "Go 引擎未连接",
                            (_, Some(_), true) => "本地引擎运行中",
                            _ => "已连接外部引擎",
                        }
                        .to_string()
                    })
                })
                .text_size(px(13.))
                .text_color(MUTED),
            ),
    )
}

fn heading(label: &'static str) -> Text {
    text(label).text_size(px(24.)).font_weight(FontWeight::BOLD)
}

fn backend_selector(ui: Ui) -> View {
    let selected = ui.state.with(|s| s.backend);
    let mut row = view().flex_row().items_center().gap_2();
    for (backend, label) in [(Backend::Native, "内置下载"), (Backend::Go, "Go 兼容")] {
        row = row.child(button(label, selected == backend, move || {
            if selected != backend {
                ui.dispatch(Command::ChooseBackend(backend));
            }
        }));
    }
    row.child(view().flex_1()).child(
        text(match selected {
            Backend::Native => "当前使用内置下载引擎",
            Backend::Go => "当前使用 Go 下载引擎",
        })
        .text_color(MUTED)
        .text_size(px(12.)),
    )
}

fn service_controls(ui: Ui) -> View {
    let state = ui.state.get();
    let mut group = view()
        .gap_4()
        .p_5()
        .rounded(px(14.))
        .border_1()
        .border_color(LINE);
    let mut actions = view().flex_row().items_center().gap_2();
    if let Some(info) = &state.service {
        let proxy = if info.proxy {
            "正在监听"
        } else {
            "未监听"
        };
        let owner = if state.owned {
            "退出应用时会停止此引擎。"
        } else {
            "此引擎由外部启动，退出应用后会继续运行。"
        };
        group = group
            .child(text(format!(
                "引擎版本    {}      ·      代理端口{proxy}",
                info.version
            )))
            .child(text(owner).text_color(MUTED).text_size(px(14.)));
        actions = actions.child(button("打开网页管理界面", false, move || {
            spawn(async move {
                if !open_url(format!("http://127.0.0.1:{}/", ui.port)).await {
                    ui.alert.set("无法打开浏览器".into());
                }
            });
        }));
    } else if state.engine.installed.is_none() {
        return group.child(
            text("直链可直接使用内置下载。微信视频识别和查看旧任务需要安装并启动 Go 引擎。")
                .text_size(px(14.))
                .text_color(MUTED),
        );
    } else {
        group = group.child(text("Go 引擎尚未连接").font_weight(FontWeight::SEMIBOLD));
        if !state.owned && !state.busy {
            // Keep download-only controls above the variable-height permission guidance.
            return group
                .child(actions
                    .child(button("仅启动下载服务", false, move || {
                        ui.dispatch(Command::Start(StartMode::DownloadOnly))
                    }))
                    .child(button("刷新连接", false, move || ui.dispatch(Command::Refresh))))
                .child(view().h(px(1.)).bg(LINE))
                .child(text("微信模式会临时接管系统代理，首次使用可能需要授权安装并信任根证书。仅下载模式不接管代理。")
                    .text_color(MUTED).text_size(px(14.)))
                .child(cache::panel(ui, &state));
        }
    }
    if state.busy {
        return group.child(text("正在处理，请稍候…"));
    }
    if state.owned {
        if state.cache_phase.is_some() {
            group = group.child(cache::panel(ui, &state));
        }
        actions = actions.child(button("停止本地引擎", false, move || {
            ui.dispatch(Command::Stop)
        }));
    }
    group.child(actions.child(button("刷新连接", false, move || {
        ui.dispatch(Command::Refresh)
    })))
}

fn proxy_panel(ui: Ui) -> View {
    let state = ui.state.get();
    let mut row = view().flex_row().items_center().justify_between().child(
        text("系统代理")
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(16.)),
    );
    let (label, detail, color) = match &state.proxy {
        ProxyState::Active { service, port } => (
            "已开启",
            format!(
                "{service}   ·   127.0.0.1:{port}   ·   原 HTTP 和 HTTPS 代理均未启用。关闭窗口后仍会运行，退出应用时恢复。"
            ),
            GREEN,
        ),
        ProxyState::Inactive => (
            "未接管",
            "仅在微信模式下接管。已开启的其他代理会保留。".into(),
            MUTED,
        ),
        ProxyState::Pending => (
            "待恢复",
            "检测到代理恢复记录，请重试。若其他实例正在管理代理，请在该实例中操作。".into(),
            ACCENT,
        ),
    };
    row = row.child(text(label).text_color(color).text_size(px(13.)));
    let mut card = view()
        .gap_2()
        .p_4()
        .rounded(px(14.))
        .border_1()
        .border_color(LINE)
        .child(row)
        .child(text(detail).text_size(px(13.)).text_color(MUTED));
    if !state.busy {
        let action = match &state.proxy {
            ProxyState::Active { .. } => Some(button("关闭系统代理", false, move || {
                ui.dispatch(Command::RestoreNetwork)
            })),
            ProxyState::Pending => Some(button("恢复网络设置", false, move || {
                ui.dispatch(Command::RestoreNetwork)
            })),
            ProxyState::Inactive if state.owned && state.service.is_some_and(|s| s.proxy) => {
                Some(button("开启系统代理", false, move || {
                    ui.dispatch(Command::EnableProxy)
                }))
            }
            _ => None,
        };
        if let Some(action) = action {
            card = card.child(view().flex_row().child(action));
        }
    }
    card
}

fn service(ui: Ui) -> View {
    view()
        .flex_1()
        .gap_4()
        .child(heading("本地引擎"))
        .child(
            text(format!("API    127.0.0.1:{}", ui.port))
                .text_size(px(13.))
                .text_color(MUTED),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .gap_4()
                    .child(dynamic(move || service_controls(ui)))
                    .child(dynamic(move || proxy_panel(ui)))
                    .child(dynamic(move || updates::panel(ui)))
                    .child(
                        text("本地数据目录")
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(14.)),
                    )
                    .child(
                        text(ui.dir.get().display().to_string())
                            .text_size(px(13.))
                            .text_color(MUTED),
                    )
                    .child(view().flex_row().child(button(
                        "在访达中打开",
                        false,
                        move || {
                            spawn(async move {
                                if let Err(e) = open_path(ui.dir.get()).await {
                                    ui.alert.set(format!("请先启动本地引擎。{e}"));
                                }
                            });
                        },
                    ))),
            ),
        )
}

fn log(ui: Ui) -> View {
    view()
        .flex_1()
        .gap_4()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(heading("本次会话"))
                .child(button("打开本地引擎日志", false, move || {
                    ui.open_log()
                })),
        )
        .child(scroll().flex_1().child(dynamic(move || {
            let mut list = view().gap_2();
            for entry in ui.state.with(|s| s.events.clone()) {
                list = list.child(
                    text(entry)
                        .py_3()
                        .text_size(px(13.))
                        .border_b_1()
                        .border_color(LINE),
                );
            }
            list
        })))
}
