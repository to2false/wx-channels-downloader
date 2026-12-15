use super::*;
use channels_core::CacheAccess;

fn reset_command(macos_major: u16) -> &'static str {
    // macOS 27 checks the individual WeChat container under a separate TCC service.
    if macos_major >= 27 {
        "tccutil reset SystemPolicyAppDataDetailed com.to2false.channelsdownloader"
    } else {
        "tccutil reset SystemPolicyAppData com.to2false.channelsdownloader"
    }
}

#[test]
fn reset_matches_macos_app_data_service_and_only_targets_this_app() {
    assert_eq!(
        reset_command(27),
        "tccutil reset SystemPolicyAppDataDetailed com.to2false.channelsdownloader"
    );
    assert_eq!(
        reset_command(14),
        "tccutil reset SystemPolicyAppData com.to2false.channelsdownloader"
    );
}

pub(super) fn panel(ui: Ui, state: &Snapshot) -> View {
    let access = state.cache_access;
    let (status, color, hint) = match access {
        CacheAccess::Unchecked => (
            "微信缓存 · 未检测",
            INK,
            "启动微信模式前请先检测权限。检测只尝试打开目录，若 macOS 询问是否允许访问其他 App 的数据，请选「允许」。",
        ),
        CacheAccess::Checking => (
            "微信缓存 · 检测中",
            MUTED,
            "请查看 macOS 的授权提示。检测不会启动引擎或接管代理。",
        ),
        CacheAccess::Readable => (
            "微信缓存 · 目录可读",
            GREEN,
            "也可以在「已发现视频」中手动读取本地记录，无需启用代理。",
        ),
        CacheAccess::Missing => (
            "微信缓存 · 未找到目录",
            ACCENT,
            "请登录 Mac 微信并播放一条视频号视频，再重新检测。",
        ),
        CacheAccess::Denied => (
            "微信缓存 · 访问被拒绝",
            ACCENT,
            "部分视频可能无法识别。请先检查系统设置中的访问权限。",
        ),
        CacheAccess::Failed => (
            "微信缓存 · 检测失败",
            ACCENT,
            "无法打开微信缓存目录，请检查微信安装和目录状态后重试。",
        ),
    };
    let mut row = view().flex_row().items_center().gap_2().child(
        text(status)
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .text_size(px(14.)),
    );
    if access != CacheAccess::Checking {
        let first = access == CacheAccess::Unchecked;
        row = row.child(button(
            if first {
                "检测微信缓存权限"
            } else {
                "重新检测"
            },
            first,
            move || {
                ui.state.update(|s| s.cache_access = CacheAccess::Checking);
                ui.dispatch(Command::CheckCache);
            },
        ));
    }
    if state.proxy == ProxyState::Inactive && access == CacheAccess::Readable && !state.busy {
        row = row.child(view().flex_1()).child(button(
            "同意并启动微信模式",
            true,
            move || ui.dispatch(Command::EnableProxy),
        ));
    }
    let note = |s: &'static str| text(s).text_size(px(13.)).text_color(MUTED);
    let mut panel = view().gap_2().child(row).child(note(hint));
    if access == CacheAccess::Denied {
        let major = os_version().0;
        let reset = reset_command(major);
        panel = panel
            .child(text("系统设置 → 隐私与安全 → 文件和文件夹 → 视频号下载器")
                .font_weight(FontWeight::MEDIUM).text_size(px(13.)))
            .child(note(
                "如有「微信」或「WeChat」数据开关，请开启后重新检测。更新临时签名版本后，旧授权可能失效。",
            ))
            .child(note(
                "仍被拒绝时，复制命令，按 ⌘Q 退出下载器后在终端执行。该命令会重置本下载器的 App 数据授权记录。",
            ))
            .child(note(if major >= 27 {
                "重新打开同一版本，检测一次，再到上述设置中允许访问微信数据并重新检测。"
            } else {
                "重新打开同一版本并检测权限，如有系统提示请选择「允许」。"
            }))
            .child(text(reset).text_size(px(12.)))
            .child(
                view()
                    .flex_row()
                    .child(button("复制重置命令", false, move || {
                        spawn(async move {
                            let message = match set_clipboard_text(reset).await {
                                ClipboardWrite::Written => "已复制命令，请退出下载器后在终端执行。",
                                _ => "未能确认复制结果，请核对命令后再执行。",
                            };
                            ui.alert.set(message.into());
                        });
                    })),
            );
    }
    panel
}
