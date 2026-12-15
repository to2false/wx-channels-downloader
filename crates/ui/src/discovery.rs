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
                            let source = if v.from_wechat {
                                "微信最近播放"
                            } else {
                                "引擎识别"
                            };
                            format!("{author}  ·  {source}")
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
                return view().child(text("请重新播放").text_color(MUTED).text_size(px(13.)));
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
    let online = state.service.is_some();
    let linked = state.discovery.connected;
    let status = if !online {
        "尚未连接下载引擎"
    } else if linked {
        "视频号页面已连接"
    } else if state.service.as_ref().is_some_and(|s| s.proxy) {
        "等待视频号页面连接"
    } else {
        "仅下载模式 · 显示已有记录"
    };
    let mut group = view().gap_2();
    let mut line = view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            view()
                .w(px(8.))
                .h(px(8.))
                .rounded_full()
                .bg(if linked { GREEN } else { MUTED }),
        )
        .child(text(status).text_size(px(13.)).text_color(MUTED))
        .child(view().flex_1());
    if state.reading_recent {
        line = line.child(text("正在读取…").text_size(px(13.)).text_color(MUTED));
    } else if linked {
        line = line.child(button("读取微信最近播放", false, move || {
            ui.dispatch(Command::ReadRecent)
        }));
    } else {
        line = line.child(button("管理下载服务", false, move || {
            ui.go(Screen::Service)
        }));
    }
    group = group.child(line);
    if let Some(message) = cache::guidance(&state) {
        let done = state.cache_phase == Some(channels_core::CachePhase::Complete);
        let mut row = view().flex_row().items_center().gap_2().child(
            text(message)
                .flex_1()
                .text_color(if done { GREEN } else { ACCENT })
                .text_size(px(13.)),
        );
        if !done && linked {
            row = row.child(button("查看缓存状态", false, move || {
                ui.go(Screen::Service)
            }));
        }
        group = group.child(row);
    }
    if let Some(warning) = state.discovery.warning {
        group = group.child(text(warning).text_color(ACCENT).text_size(px(13.)));
    }
    if let Some(result) = state.discovery_result {
        group = group.child(text(result).text_color(MUTED).text_size(px(13.)));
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
                .child(button("刷新", false, move || {
                    ui.dispatch(Command::Discover)
                })),
        )
        .child(dynamic(move || backend_selector(ui)))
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
                            let hint = if s.discovery.connected {
                                "请播放一条普通视频，也可以手动读取微信最近播放。"
                            } else if s.service.as_ref().is_some_and(|s| s.proxy) {
                                "请关闭旧的视频号窗口，从微信侧栏重新打开并播放视频。"
                            } else {
                                "在服务管理中开启微信模式，再打开视频号播放视频。"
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
            if count > 0 && !state.busy {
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
