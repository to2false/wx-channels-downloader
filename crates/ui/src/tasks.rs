use super::*;
use channels_core::{Action, PAGE_SIZE, Status, Task};
use nsh_core::element::input;

fn bytes(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    let mut value = value as f64;
    for unit in ["KB", "MB", "GB", "TB"] {
        value /= 1024.;
        if value < 1024. || unit == "TB" {
            return format!("{value:.1} {unit}");
        }
    }
    unreachable!()
}

fn row(ui: Ui, task: ReadSignal<Task>) -> View {
    let summary = move || {
        task.with(|t| {
            let label = match t.status {
                Status::Waiting => "等待开始",
                Status::Preparing => "准备中",
                Status::Downloading => "下载中",
                Status::Paused => "已暂停",
                Status::Merging => "合并中",
                Status::Finished => "已完成",
                Status::Failed => "失败",
                Status::Cancelled => "已取消",
                Status::Unknown => "未知状态",
            };
            if !t.error.is_empty() {
                return format!("{label}  ·  {}", t.error);
            }
            if t.status == Status::Finished {
                return format!("{label}  ·  {}", bytes(t.size));
            }
            let total = if t.size > 0 {
                format!(" / {}  ·  {:.1}%", bytes(t.size), t.progress)
            } else {
                String::new()
            };
            let rate = if t.speed > 0 {
                format!("  ·  {}/s", bytes(t.speed))
            } else {
                String::new()
            };
            format!("{label}  ·  {}{total}{rate}", bytes(t.downloaded))
        })
    };
    view()
        .flex_row()
        .items_center()
        .gap_4()
        .py_4()
        .border_b_1()
        .border_color(LINE)
        .child(
            view()
                .w(px(48.))
                .h(px(48.))
                .rounded(px(10.))
                .bg(SELECT)
                .items_center()
                .justify_center()
                .child(art::icon("M3 4h18v16H3zM10 8l6 4-6 4Z", true)),
        )
        .child(
            view()
                .flex_1()
                .gap_2()
                .overflow_hidden()
                .child(
                    text(move || task.with(|t| t.name.clone()))
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(15.)),
                )
                .child(
                    view()
                        .h(px(4.))
                        .bg(LINE)
                        .rounded_full()
                        .overflow_hidden()
                        .child(
                            view()
                                .h_full()
                                .rounded_full()
                                .w(move || relative(task.with(|t| t.progress as f32 / 100.)))
                                .bg(move || {
                                    task.with(|t| {
                                        if t.status == Status::Finished {
                                            GREEN
                                        } else {
                                            ACCENT
                                        }
                                    })
                                }),
                        ),
                )
                .child(
                    text(summary)
                        .text_color(MUTED)
                        .text_size(px(12.))
                        .truncate(),
                ),
        )
        .child(dynamic(move || {
            let mut actions = view().flex_row().gap_2();
            let t = task.get();
            if let Some(action) = t.status.action() {
                let label = match action {
                    Action::Pause => "暂停",
                    Action::Resume => "继续",
                    Action::Retry => "重试",
                    Action::Start => "开始",
                };
                actions = actions.child(button(label, false, move || {
                    ui.dispatch(Command::Apply(t.id, action))
                }));
            } else if t.status == Status::Finished {
                if let Some(file) = t.file {
                    actions = actions.child(button("显示文件", false, move || {
                        let path = file.clone();
                        spawn(async move {
                            if let Err(error) = reveal_path(path).await {
                                ui.alert.set(error);
                            }
                        });
                    }));
                }
                actions = actions.child(button("移除记录", false, move || {
                    ui.adding.set(false);
                    ui.clearing.set(Some(ClearFinished::One(t.id)));
                }));
            }
            actions
        }))
}

fn clear_confirmation(ui: Ui) -> View {
    let Some(target) = ui.clearing.get() else {
        return view();
    };
    let question = match target {
        ClearFinished::One(id) => {
            let Some(name) = ui.state.with(|s| {
                s.page
                    .tasks
                    .iter()
                    .find(|t| t.id == id && t.status == Status::Finished)
                    .map(|t| t.name.clone())
            }) else {
                return view();
            };
            format!("移除「{name}」的完成记录？")
        }
        ClearFinished::All(count) => format!("清理全部 {count} 条已完成记录？"),
    };
    view()
        .p_3()
        .gap_2()
        .rounded(px(10.))
        .bg(SIDE)
        .child(
            text(question)
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(14.)),
        )
        .child(
            text("仅移除任务记录，已下载的文件会保留。")
                .text_size(px(13.))
                .text_color(MUTED),
        )
        .child(
            view()
                .flex_row()
                .gap_2()
                .child(button("取消", false, move || ui.clearing.set(None)))
                .child(button("确认清理", true, move || {
                    ui.clearing.set(None);
                    ui.dispatch(Command::ClearFinished(target));
                })),
        )
}

fn add_task(ui: Ui) -> View {
    let submit = move || ui.dispatch(Command::Create(ui.draft.get()));
    view()
        .gap_2()
        .border_1()
        .border_color(LINE)
        .rounded(px(10.))
        .p_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    input()
                        .test_id("download-url")
                        .flex_1()
                        .h(px(34.))
                        .px_2()
                        .bg(SIDE)
                        .rounded(px(6.))
                        .text_size(px(14.))
                        .placeholder("粘贴 HTTP 或 HTTPS 文件直链")
                        .value(ui.draft)
                        .on_change(move |s: &str| ui.draft.set(s.to_owned()))
                        .on_submit(move |_: &str| submit()),
                )
                .child(button("取消", false, move || ui.adding.set(false)))
                .child(button("加入队列", true, submit)),
        )
        .child(
            text("直链加入队列后需手动开始。视频号内容请从「已发现视频」选择下载。")
                .text_size(px(12.))
                .text_color(MUTED),
        )
}

pub(super) fn list(ui: Ui, filter: Filter) -> View {
    let title = match filter {
        Filter::All => "下载任务",
        Filter::Active => "进行中的任务",
        Filter::Paused => "暂停的任务",
        Filter::Finished => "已完成的任务",
        Filter::Failed => "失败与取消的任务",
    };
    let online = move || {
        ui.state
            .with(|s| s.backend == Backend::Native || s.service.is_some())
    };
    view()
        .flex_1()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(heading(title))
                .child(dynamic(move || {
                    let mut buttons = view().flex_row().gap_2().items_center().child(button(
                        "刷新",
                        false,
                        move || {
                            ui.dispatch(Command::Query(Query {
                                filter,
                                page: ui.state.with(|s| s.query.page),
                            }))
                        },
                    ));
                    if online() {
                        if filter == Filter::Finished
                            && let Some(count) = ui.state.with(|s| {
                                (s.query.filter == filter && s.page.total > 0 && !s.busy)
                                    .then_some(s.page.total)
                            })
                        {
                            buttons = buttons.child(button("清理已完成", false, move || {
                                ui.adding.set(false);
                                ui.clearing.set(Some(ClearFinished::All(count)));
                            }));
                        }
                        buttons = buttons.child(button("＋ 新建任务", true, move || {
                            ui.clearing.set(None);
                            ui.adding.set(true)
                        }));
                    }
                    buttons
                })),
        )
        .child(dynamic(move || backend_selector(ui)))
        .child(when(
            move || ui.clearing.get().is_some() && online(),
            move || dynamic(move || clear_confirmation(ui)),
        ))
        .child(when(
            move || ui.adding.get() && online(),
            move || add_task(ui),
        ))
        .child(view().h(px(1.)).bg(LINE))
        .child(when(
            move || ui.state.with(|s| s.page.tasks.is_empty()),
            move || {
                view()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(art::illustration())
                    .child(
                        text(move || {
                            if online() {
                                "暂无任务"
                            } else {
                                "尚未连接下载引擎"
                            }
                            .to_owned()
                        })
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        text(move || {
                            if !online() && ui.state.with(|s| s.engine.installed.is_none()) {
                                "首次使用请在服务管理中下载或导入引擎。"
                            } else if !online() {
                                "启动本地引擎，或连接已在运行的下载服务。"
                            } else if filter == Filter::All {
                                "前往「已发现视频」选择下载，或新建直链任务。"
                            } else {
                                "此分类目前没有下载任务。"
                            }
                            .to_string()
                        })
                        .text_size(px(14.))
                        .text_color(MUTED),
                    )
                    .child(when(
                        move || online() && filter == Filter::All,
                        move || {
                            view()
                                .pt_2()
                                .flex_row()
                                .gap_2()
                                .child(button("查看已发现视频", true, move || {
                                    ui.go(Screen::Discovery)
                                }))
                                .child(button("管理下载服务", false, move || {
                                    ui.go(Screen::Service)
                                }))
                        },
                    ))
                    .child(when(
                        move || !online(),
                        move || {
                            view().pt_2().child(button("管理下载服务", true, move || {
                                ui.go(Screen::Service)
                            }))
                        },
                    ))
            },
        ))
        .child(when(
            move || ui.state.with(|s| !s.page.tasks.is_empty()),
            move || {
                scroll().flex_1().child(each(
                    move || ui.state.with(|s| s.page.tasks.clone()),
                    |t| t.id,
                    move |t, _| row(ui, t),
                ))
            },
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .border_t_1()
                .border_color(LINE)
                .pt_3()
                .child(
                    text(move || ui.state.with(|s| format!("共 {} 项", s.page.total)))
                        .text_size(px(12.))
                        .text_color(MUTED),
                )
                .child(view().flex_1())
                .child(dynamic(move || {
                    ui.state.with(|s| {
                        let mut pager = view().flex_row().gap_2().items_center();
                        let page = s.query.page;
                        let count = s.page.total.div_ceil(PAGE_SIZE);
                        if page > 1 {
                            pager = pager.child(button("上一页", false, move || {
                                ui.dispatch(Command::Query(Query {
                                    filter,
                                    page: page - 1,
                                }))
                            }));
                        }
                        if count > 1 {
                            pager =
                                pager.child(text(format!("{page} / {count}")).text_size(px(12.)));
                        }
                        if page < count {
                            pager = pager.child(button("下一页", false, move || {
                                ui.dispatch(Command::Query(Query {
                                    filter,
                                    page: page + 1,
                                }))
                            }));
                        }
                        pager
                    })
                }))
                .child(
                    text(move || {
                        ui.state.with(|s| {
                            format!(
                                "本页速度   {}/s",
                                bytes(s.page.tasks.iter().map(|t| t.speed).sum())
                            )
                        })
                    })
                    .text_color(MUTED)
                    .text_size(px(12.)),
                ),
        )
}
