use super::*;
use channels_core::Video;

fn row(ui: Ui, video: ReadSignal<Video>) -> View {
    let selected = move || video.with(|v| ui.selected.with(|ids| ids.contains(&v.id)));
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .py_3()
        .border_b_1()
        .border_color(LINE)
        .child(
            view()
                .w(px(50.))
                .h(px(42.))
                .rounded(px(8.))
                .items_center()
                .justify_center()
                .bg(move || if selected() { SELECT } else { SIDE })
                .child(dynamic(move || {
                    art::icon(
                        if selected() {
                            "M5 12l4 4L19 6"
                        } else {
                            "M5 3l15 9-15 9Z"
                        },
                        true,
                    )
                })),
        )
        .child(
            view()
                .flex_1()
                .gap_1()
                .overflow_hidden()
                .child(
                    text(move || {
                        video.with(|v| {
                            if v.title.trim().is_empty() {
                                format!("视频 {}", v.id)
                            } else {
                                v.title.split_whitespace().collect::<Vec<_>>().join(" ")
                            }
                        })
                    })
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(15.)),
                )
                .child(
                    text(move || {
                        video.with(|v| {
                            let author = if v.author.trim().is_empty() {
                                "未知作者"
                            } else {
                                &v.author
                            };
                            format!("{author}  ·  微信缓存")
                        })
                    })
                    .truncate()
                    .text_color(MUTED)
                    .text_size(px(13.)),
                ),
        )
        .child(dynamic(move || {
            let item = video.get();
            if item.submitted {
                return view().child(text("已提交").text_color(GREEN).text_size(px(13.)));
            }
            if !item.available {
                return view().child(
                    text("缺少有效播放信息")
                        .text_color(MUTED)
                        .text_size(px(13.)),
                );
            }
            let active = selected();
            button(
                if active { "取消选择" } else { "选择" },
                active,
                move || {
                    ui.selected.update(|ids| {
                        if active {
                            ids.retain(|id| id != &item.id)
                        } else if !ids.contains(&item.id) {
                            ids.push(item.id.clone())
                        }
                    })
                },
            )
        }))
}

fn connection(ui: Ui) -> View {
    let state = ui.state.get();
    let active = matches!(state.proxy, ProxyState::Active { .. });
    let status = if state.scanning {
        "正在读取微信缓存…"
    } else if state.discovery.detected {
        "已检测到视频号相关连接"
    } else if active {
        "微信模式已启动，等待视频号连接"
    } else {
        "本地记录 · 手动读取"
    };
    let mut group =
        view().gap_2().child(
            view()
                .flex_row()
                .gap_2()
                .items_center()
                .child(view().w(px(8.)).h(px(8.)).rounded_full().bg(if active {
                    GREEN
                } else {
                    MUTED
                }))
                .child(text(status).flex_1().text_color(MUTED).text_size(px(13.)))
                .child(button("管理下载服务", false, move || {
                    ui.go(Screen::Service)
                })),
        );
    if let Some(message) = state.discovery_result {
        group = group.child(text(message).text_size(px(13.)).text_color(MUTED));
    }
    group
}

pub(super) fn list(ui: Ui) -> View {
    let empty = move || ui.state.with(|s| s.discovery.videos.is_empty());
    view()
        .flex_1()
        .gap_3()
        .child(
            view()
                .flex_row()
                .gap_2()
                .items_center()
                .child(heading("已发现视频"))
                .child(view().flex_1())
                .child(dynamic(move || {
                    if ui.state.with(|s| s.scanning) {
                        return view();
                    }
                    let label = if ui.state.with(|s| s.discovery.scanned) {
                        "刷新"
                    } else {
                        "读取本地记录"
                    };
                    button(label, false, move || ui.dispatch(Command::Discover))
                })),
        )
        .child(dynamic(move || connection(ui)))
        .child(view().h(px(1.)).bg(LINE))
        .child(when(empty, move || {
            view()
                .flex_1()
                .gap_3()
                .items_center()
                .justify_center()
                .child(art::illustration())
                .child(
                    text("暂未发现视频")
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(18.)),
                )
                .child(
                    text(move || {
                        ui.state.with(|s| {
                            let hint = if s.discovery.scanned {
                                "缓存中暂无视频详情。请在微信播放普通视频后刷新，部分微信版本可能不缓存详情。"
                            } else {
                                "读取本机微信缓存，或在服务管理中启动微信模式自动发现。"
                            };
                            hint.to_owned()
                        })
                    })
                    .text_color(MUTED)
                    .text_size(px(14.)),
                )
        }))
        .child(when(
            move || !empty(),
            move || {
                scroll().flex_1().child(each(
                    move || ui.state.with(|s| s.discovery.videos.clone()),
                    |v| v.id.clone(),
                    move |v, _| row(ui, v),
                ))
            },
        ))
        .child(dynamic(move || {
            let state = ui.state.get();
            let videos = &state.discovery.videos;
            let available: Vec<_> = videos
                .iter()
                .filter(|v| v.available && !v.submitted)
                .map(|v| v.id.clone())
                .collect();
            let count = ui.selected.with(Vec::len);
            let mut footer = view()
                .border_t_1()
                .border_color(LINE)
                .pt_3()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    text(format!("共 {} 条视频", videos.len()))
                        .text_color(MUTED)
                        .text_size(px(13.)),
                );
            footer=footer.child(text(format!("可选 {} 条",available.len())).text_color(MUTED).text_size(px(13.)));
            if !available.is_empty() {
                let all = available.len() == count;
                footer = footer.child(button(
                    if all { "取消全选" } else { "全选" },
                    false,
                    move || {
                        ui.selected
                            .set(if all { vec![] } else { available.clone() })
                    },
                ));
            }
            footer = footer.child(view().flex_1());
            if count > 0 && !state.busy && state.ready {
                footer = footer
                    .child(text(format!("已选 {count} 条")).text_size(px(13.)))
                    .child(button("下载所选", true, move || {
                        ui.dispatch(Command::DownloadVideos(ui.selected.get()))
                    }));
            } else if !videos.is_empty() {
                footer = footer.child(button("查看任务", false, move || {
                    ui.go(Screen::Tasks(Filter::All))
                }));
            }
            footer
        }))
}
