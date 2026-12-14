use super::*;
use nsh_core::file_dialog::OpenDialog;

#[derive(Clone, PartialEq)]
pub(super) enum Confirm {
    Install(String),
    Import(PathBuf),
    Rollback(String),
}

fn select_file(ui: Ui) {
    spawn(async move {
        match pick_paths(
            OpenDialog::files().title("选择官方 Apple Silicon ZIP 或已核验的 wx_video_download"),
        )
        .await
        {
            Ok(Some(files)) => {
                if let Some(path) = files.into_iter().next() {
                    ui.confirm.set(Some(Confirm::Import(path)));
                }
            }
            Ok(None) => {}
            Err(e) => ui.alert.set(e),
        }
    });
}

fn confirmation(ui: Ui, choice: Confirm, running: bool) -> View {
    let mut question = match &choice {
        Confirm::Install(tag) => format!("下载并安装 {tag}？"),
        Confirm::Import(path) => format!(
            "校验并导入 {}？",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
        Confirm::Rollback(tag) => format!("切换回 {tag}？"),
    };
    if running {
        question.push_str(" 本地引擎将重启，进行中的下载可能暂停。");
    }
    view()
        .gap_3()
        .p_3()
        .rounded(px(9.))
        .bg(SIDE)
        .child(text(question).text_size(px(14.)))
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(button("确认", true, move || {
                    ui.confirm.set(None);
                    ui.dispatch(match choice.clone() {
                        Confirm::Install(tag) => Command::Install(tag),
                        Confirm::Import(path) => Command::Import(path),
                        Confirm::Rollback(_) => Command::Rollback,
                    });
                }))
                .child(button("取消", false, move || ui.confirm.set(None))),
        )
}

pub(super) fn panel(ui: Ui) -> View {
    let state = ui.state.get();
    let info = state.engine;
    let current = info.installed.as_ref().map_or_else(
        || "未安装".to_owned(),
        |tag| format!("{tag} · {:.1} MB", info.size as f64 / 1e6),
    );
    let latest = info.latest.as_deref().unwrap_or("待检查");
    let mut card = view()
        .gap_3()
        .p_5()
        .rounded(px(14.))
        .border_1()
        .border_color(LINE)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("引擎版本")
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(16.)),
                )
                .child(
                    text("GitHub Releases  ·  Apple Silicon")
                        .text_size(px(12.))
                        .text_color(MUTED),
                ),
        )
        .child(
            view()
                .flex_row()
                .gap_5()
                .child(text(format!("本地    {current}")).text_size(px(14.)))
                .child(
                    text(format!("最新    {latest}"))
                        .text_size(px(14.))
                        .text_color(MUTED),
                ),
        );
    if let Some(tag) = &info.latest {
        let title = match &info.installed {
            None => "可下载",
            Some(old) if tag > old => "发现新版本",
            Some(old) if tag == old => "已是最新版本",
            Some(_) => "本地版本较新",
        };
        card = card.child(
            text(format!(
                "{title}  ·  {tag}  ·  {:.2} MB",
                info.download_size as f64 / 1e6
            ))
            .text_color(ACCENT)
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(13.)),
        );
        if !info.notes.is_empty() && info.installed.as_ref().is_none_or(|old| old < tag) {
            card = card.child(
                text(info.notes.trim().to_owned())
                    .text_color(MUTED)
                    .text_size(px(13.)),
            );
        }
    }
    if let Some(msg) = state.updating {
        return card.child(text(msg).text_color(ACCENT).text_size(px(14.)));
    }
    if let Some(msg) = state.update_message {
        card = card.child(text(msg).text_color(MUTED).text_size(px(13.)));
    }
    if state.busy {
        return card;
    }
    if let Some(choice) = ui.confirm.get() {
        return card.child(confirmation(ui, choice, state.owned));
    }
    let mut buttons = view().flex_row().gap_2().items_center();
    if let Some(tag) = info.latest
        && info.installed.as_ref().is_none_or(|old| old <= &tag)
    {
        let label = match &info.installed {
            None => "下载并安装",
            Some(old) if old == &tag => "重新安装",
            Some(_) => "更新引擎",
        };
        buttons = buttons.child(button(label, true, move || {
            if info.installed.is_none() && !state.owned {
                ui.dispatch(Command::Install(tag.clone()));
            } else {
                ui.confirm.set(Some(Confirm::Install(tag.clone())));
            }
        }));
    }
    buttons = buttons
        .child(button("检查更新", false, move || {
            ui.dispatch(Command::CheckUpdate)
        }))
        .child(button("导入本地文件", false, move || select_file(ui)));
    if let Some(tag) = info.previous {
        buttons = buttons.child(button("回退版本", false, move || {
            ui.confirm.set(Some(Confirm::Rollback(tag.clone())))
        }));
    }
    card.child(buttons)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("每天自动检查更新")
                        .text_size(px(13.))
                        .text_color(MUTED),
                )
                .child(button(
                    if info.automatic {
                        "已开启"
                    } else {
                        "已关闭"
                    },
                    false,
                    move || ui.dispatch(Command::SetAutomatic(!info.automatic)),
                )),
        )
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(button("打开引擎目录", false, move || {
                    spawn(async move {
                        let path = ui.dir.get().join("engines");
                        if let Err(e) = std::fs::create_dir_all(&path) {
                            ui.alert.set(e.to_string());
                            return;
                        }
                        if let Err(e) = open_path(path).await {
                            ui.alert.set(e);
                        }
                    });
                })),
        )
}
