use super::*;
use channels_core::Video;
use nsh_core::element::input;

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
                            author.to_owned()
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
            if item.can_resolve
                && ui.state.with(|s| {
                    matches!(s.discovery.source, Source::Local { page: true }) && !s.scanning
                })
            {
                return button("获取详情", false, move || {
                    ui.dispatch(Command::ReadDetail(item.id.clone()))
                });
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

pub(super) fn controls(ui: Ui) -> View {
    let state = ui.state.get();
    let source = state.discovery.source;
    let status = match source {
        Source::Idle if state.scanning => "正在连接…",
        Source::Idle => "未开启",
        Source::Proxy => "微信模式已开启",
        Source::Listening => "正在接收本机上报",
        Source::Local { page: true } => "视频号页面已连接",
        Source::Local { page: false } => "仅有浏览记录，页面未连接",
    };
    let active = source != Source::Idle;
    let mut row = view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            view()
                .w(px(8.))
                .h(px(8.))
                .rounded_full()
                .bg(if active { GREEN } else { MUTED }),
        )
        .child(text(status).text_color(MUTED).text_size(px(13.)))
        .child(view().flex_1());
    if !active && !state.scanning {
        row = row
            .child(button("接收视频记录", false, move || {
                ui.dispatch(Command::Listen)
            }))
            .child(button("连接本机服务", false, move || {
                ui.dispatch(Command::Discover)
            }));
        if !state.busy && state.proxy == ProxyState::Inactive {
            row = row.child(button("开启微信模式", true, move || {
                ui.dispatch(Command::EnableProxy)
            }));
        }
    } else {
        if matches!(source, Source::Local { page: true }) && !state.scanning {
            row = row.child(button("读取最近播放", false, move || {
                ui.dispatch(Command::ReadRecent)
            }));
        }
        let stop = match source {
            Source::Listening => "停止接收",
            Source::Proxy => "关闭微信模式",
            _ => "断开连接",
        };
        row = row.child(button(stop, false, move || {
            ui.dispatch(Command::StopDiscovery)
        }));
    }
    let mut group = view().gap_2().child(row);
    if matches!(source, Source::Local { page: true }) && !state.scanning {
        let submit = move || {
            let link = ui.discovery_link.get();
            if !link.trim().is_empty() {
                ui.dispatch(Command::ReadDetailLink(link));
            }
        };
        group = group.child(
            view()
                .flex_row()
                .gap_2()
                .child(
                    input()
                        .flex_1()
                        .h(px(34.))
                        .px_2()
                        .bg(SIDE)
                        .rounded(px(6.))
                        .text_size(px(14.))
                        .placeholder("粘贴视频号分享链接获取详情")
                        .value(ui.discovery_link)
                        .on_change(move |value: &str| ui.discovery_link.set(value.to_owned()))
                        .on_submit(move |_: &str| submit()),
                )
                .child(button("获取详情", false, submit)),
        );
    }
    if source == Source::Idle && !state.scanning {
        group = group.child(
            text("微信模式会临时开启系统代理，并请求管理员授权信任本次根 CA，用于解析视频号 HTTPS 数据。关闭模式时恢复代理并撤销信任。")
                .text_size(px(13.))
                .text_color(MUTED),
        );
    }
    if state.discovery.https_detected {
        group = group.child(
            text("已建立视频号 HTTPS 连接，正在识别视频。")
                .text_size(px(13.))
                .text_color(MUTED),
        );
    }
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
                    if ui
                        .state
                        .with(|s| s.scanning || !matches!(s.discovery.source, Source::Local { .. }))
                    {
                        return view();
                    }
                    button("刷新", false, move || ui.dispatch(Command::Discover))
                }))
                .child(button("管理下载服务", false, move || {
                    ui.go(Screen::Service)
                })),
        )
        .child(dynamic(move || controls(ui)))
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
                            let hint = match s.discovery.source {
                                Source::Idle => "开启微信模式自动识别，或选择本机数据源。",
                                Source::Proxy => {
                                    "请在微信中播放视频。客户端会识别视频号 HTTPS 响应和可直接下载的 MP4。"
                                }
                                Source::Listening => {
                                    "等待本机工具上报。打开微信页面本身不会发送记录。"
                                }
                                Source::Local { page: true } => "请播放普通视频，或读取最近播放。",
                                Source::Local { page: false } => {
                                    "服务中暂无记录，请检查数据提供方是否已连接视频号页面。"
                                }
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
            footer = footer.child(
                text(format!("可选 {} 条", available.len()))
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
