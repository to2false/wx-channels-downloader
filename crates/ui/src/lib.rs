mod art;
mod discovery;
mod tasks;

use channels_core::{
    CertificateStatus, ClearFinished, Command, Filter, ProxyState, Query, Snapshot, Source,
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
    adding: Signal<bool>,
    https_help: Signal<bool>,
    clearing: Signal<Option<ClearFinished>>,
    selected: Signal<Vec<String>>,
    draft: Signal<String>,
    discovery_link: Signal<String>,
    alert: Signal<String>,
}

impl Ui {
    fn dispatch(self, cmd: Command) {
        if matches!(cmd, Command::Query(_)) {
            self.clearing.set(None);
        }
        if matches!(
            cmd,
            Command::Create(_)
                | Command::Apply(..)
                | Command::ClearFinished(_)
                | Command::DownloadVideos(_)
                | Command::RestoreNetwork
                | Command::EnableProxy
        ) {
            if self.state.with(|s| s.busy) {
                return;
            }
            self.state.update(|s| s.busy = true);
        }
        self.alert.set(String::new());
        if self.send.with(|tx| tx.send(cmd)).is_err() {
            self.alert.set("下载服务已停止，请重新打开应用".into());
        }
    }

    fn go(self, screen: Screen) {
        self.clearing.set(None);
        self.screen.set(screen);
        self.adding.set(false);
        if let Screen::Tasks(filter) = screen {
            self.dispatch(Command::Query(Query { filter, page: 1 }));
        }
    }

    fn quit(self) {
        if self.send.with(|tx| tx.send(Command::Quit)).is_err() {
            desk::quit();
        }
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
) -> impl IntoElement {
    let ui = Ui {
        send: stored(tx),
        state: signal(Snapshot::default()),
        screen: signal(Screen::Tasks(Filter::All)),
        dir: stored(dir),
        adding: signal(false),
        https_help: signal(false),
        clearing: signal(None),
        selected: signal(Vec::new()),
        draft: signal(String::new()),
        discovery_link: signal(String::new()),
        alert: signal(String::new()),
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
            if next.https.is_none() {
                ui.https_help.set(false);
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
                    text(move || ui.state.with(|s| s.page.counts[i].to_string()))
                        .text_size(px(12.))
                        .text_color(MUTED),
                );
            } else if screen == Screen::Discovery {
                item = item.child(
                    text(move || ui.state.with(|s| s.discovery.videos.len().to_string()))
                        .text_size(px(12.))
                        .text_color(ACCENT),
                );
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
            .child(
                view()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .bg(move || ui.state.with(|s| if s.ready { GREEN } else { MUTED })),
            )
            .child(
                text(move || {
                    ui.state.with(|s| {
                        match (s.busy, &s.proxy, s.ready) {
                            (true, _, _) => "正在处理…",
                            (_, ProxyState::Pending, _) => "代理待恢复",
                            (_, ProxyState::Active { .. }, _) => "微信模式运行中",
                            (_, _, true) => "内置下载可用",
                            _ => "任务记录不可用",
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
            "开启时需授权信任本次根 CA，关闭后撤销信任。已有代理会保留。".into(),
            MUTED,
        ),
        ProxyState::Pending => (
            "待恢复",
            "代理设置或根 CA 信任待恢复，请重试。若其他实例正在管理代理，请在该实例中操作。".into(),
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
            ProxyState::Inactive if matches!(state.discovery.source, Source::Local { .. }) => {
                Some(button("临时开启系统代理", false, move || {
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

fn https_panel(ui: Ui) -> View {
    let endpoint = ui.state.with(|s| s.https.clone());
    let mut row = view().flex_row().items_center().justify_between().child(
        text("本机 HTTPS 代理")
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(16.)),
    );
    row = match &endpoint {
        Some(_) => row.child(button("停止 HTTPS 代理", false, move || {
            ui.dispatch(Command::StopHttps)
        })),
        None => row.child(button("启动 HTTPS 代理", false, move || {
            ui.dispatch(Command::StartHttps)
        })),
    };
    let mut card = view()
        .gap_2()
        .p_4()
        .rounded(px(14.))
        .border_1()
        .border_color(LINE)
        .child(row)
        .child(
            text("仅供手动配置的客户端使用。独立于微信模式，不修改系统代理或钥匙串。")
                .text_size(px(13.))
                .text_color(MUTED),
        );
    if let Some(endpoint) = endpoint {
        let address = format!("https://127.0.0.1:{}", endpoint.port);
        let path = endpoint.certificate.display().to_string();
        let (label, color) = match &endpoint.status {
            CertificateStatus::Checking => ("正在检测系统信任…", MUTED),
            CertificateStatus::Verified => ("macOS 验证通过", GREEN),
            CertificateStatus::NotVerified => ("macOS 验证未通过", MUTED),
            CertificateStatus::Unavailable(_) => ("无法检测证书", ACCENT),
        };
        let mut status = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(text(label).text_size(px(13.)).text_color(color))
            .child(view().flex_1());
        if endpoint.status != CertificateStatus::Checking {
            status = status.child(button("重新检测", false, move || {
                ui.state.update(|s| {
                    if let Some(active) = &mut s.https {
                        active.status = CertificateStatus::Checking;
                    }
                });
                ui.dispatch(Command::CheckHttps)
            }));
        }
        if let CertificateStatus::Unavailable(error) = endpoint.status {
            return card.child(status).child(
                text(format!("{error}。请先重启本机 HTTPS 代理。"))
                    .text_size(px(13.))
                    .text_color(ACCENT),
            );
        }
        let show = ui.https_help.get();
        card = card.child(status.child(button(
            if show { "收起说明" } else { "配置说明" },
            false,
            move || ui.https_help.set(!show),
        )));
        let copy = move |value: String| {
            spawn(async move {
                if set_clipboard_text(value).await == ClipboardWrite::Failed {
                    ui.alert.set("写入剪贴板失败".into());
                }
            });
        };
        let mut actions = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(text(address.clone()).text_size(px(14.)).text_color(GREEN))
            .child(view().flex_1())
            .child(button("复制地址", false, move || copy(address.clone())));
        if endpoint.status != CertificateStatus::Checking {
            actions = actions.child(button("复制证书路径", false, move || {
                copy(path.clone())
            }));
        }
        let digest = &endpoint.fingerprint;
        card = card
            .child(actions)
            .child(
                text("自签根 CA 证书  ·  用于信任本次本机 HTTPS 代理  ·  每次启动重新生成，24 小时有效")
                    .text_size(px(13.))
                    .text_color(MUTED),
            )
            .child(
                text(format!(
                    "SHA-256  {} {} {} {}",
                    &digest[..16],
                    &digest[16..32],
                    &digest[32..48],
                    &digest[48..]
                ))
                .text_size(px(12.))
                .text_color(MUTED),
            );
        if show {
            card = card.child(view().p_3().gap_2().rounded(px(8.)).bg(SIDE)
                .child(text("仅为使用方配置根 CA").font_weight(FontWeight::MEDIUM).text_size(px(14.)))
                .child(text("1. 将上方地址填入使用方应用的 HTTPS 代理设置。").text_size(px(13.)))
                .child(text("2. 在该应用中导入本次根 CA PEM，核对 SHA-256 指纹后再确认信任。").text_size(px(13.)))
                .child(text("3. 保持目标网站的证书校验开启。代理重启后请更新地址和证书。").text_size(px(13.)))
                .child(text("系统验证只反映 macOS 对本机证书的判断。应用单独信任后，这里仍可能显示未通过。无需修改系统信任。").text_color(MUTED).text_size(px(13.))));
        }
    }
    card
}

fn service(ui: Ui) -> View {
    view()
        .flex_1()
        .gap_4()
        .child(heading("微信模式"))
        .child(
            scroll().flex_1().child(
                view()
                    .gap_4()
                    .child(view().p_4().gap_3().rounded(px(14.)).border_1().border_color(LINE)
                        .child(text("视频数据源").font_weight(FontWeight::SEMIBOLD))
                        .child(text("微信模式由客户端直接识别视频。也可连接本机服务读取记录，或接收其他工具上报的视频。").text_size(px(13.)).text_color(MUTED))
                        .child(dynamic(move || discovery::controls(ui)))
                        .child(text(move||ui.state.with(|s|format!("本机接收地址    http://127.0.0.1:{}/api/browse_history/create",s.discovery.port))).text_size(px(12.)).text_color(MUTED)))
                    .child(dynamic(move || proxy_panel(ui)))
                    .child(view().flex_row().child(button("查看已发现视频",false,move||ui.go(Screen::Discovery))))
                    .child(dynamic(move || https_panel(ui)))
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
                                    ui.alert.set(format!("无法打开数据目录。{e}"));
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
                .child(heading("本次会话")),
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
