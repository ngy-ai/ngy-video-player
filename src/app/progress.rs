//! 播放进度：记录每个文件看到哪儿，并提供一张手工挑选的面板。
//!
//! 记录本身在 `crate::progress`（纯数据 + 落盘）。这里只管两件事：
//!
//! 1. 播放中隔几秒把位置写进记录，暂停 / 换片 / 退出各补一次；
//! 2. 「播放 > 播放进度…」列出最近的十条，点一条就从那儿接着放。
//!
//! 自动续播（设置里的开关）只决定**打开文件时**要不要跳到记录的位置；
//! 面板里的「继续」是用户的明确指令，即使开关关着也照跳。

use super::*;
use crate::progress::MIN_POSITION;

/// 位置变化超过这个秒数才记一次：每帧都记会让进度文件的顺序一直抖。
const PROGRESS_STEP: f64 = 5.0;

/// 写盘的最短间隔。记录先进内存，攒够这么久（或暂停、换片、退出）才落盘。
const PROGRESS_SAVE_INTERVAL: Duration = Duration::from_secs(30);

impl PlayerApp {
    /// 把当前文件的位置记进进度表。播放事件每来一次都会调，内部自己去重。
    pub(super) fn track_playback_progress(&mut self) {
        // 工程模式里 mpv 放的是预览素材，位置在一条素材里来回跳，那不是「看到哪儿」；
        // 试听原片也一样，属于工作状态而不是观看记录。
        if self.project.is_some() || self.audition.is_some() {
            return;
        }
        if self.snapshot.idle {
            return;
        }
        let Some(path) = self.snapshot.path.clone() else {
            return;
        };
        let position = self.snapshot.position;
        if !position.is_finite() || position < MIN_POSITION {
            return;
        }
        // 位置没挪动多少就不动记录：否则每一拍都会把这条挪到最前、还让界面重绘。
        if self
            .progress_seen
            .as_ref()
            .is_some_and(|(seen, at)| seen == &path && (position - at).abs() < PROGRESS_STEP)
        {
            return;
        }
        self.progress_seen = Some((path.clone(), position));
        if !self
            .progress
            .record(&path, position, self.snapshot.duration)
        {
            return;
        }
        // 暂停时立刻落盘（用户可能就此关程序），播放中按间隔摊开。
        if self.snapshot.paused || self.progress_saved_at.elapsed() >= PROGRESS_SAVE_INTERVAL {
            self.progress.save();
            self.progress_saved_at = Instant::now();
        }
    }

    /// 打开「播放进度」面板。再点一次入口就收起。
    pub(super) fn open_progress_dialog(&mut self, cx: &mut Context<Self>) {
        if self.progress_dialog {
            self.close_progress_dialog(cx);
            return;
        }
        // 模态互斥：叠在一起会抢同一份按键。
        self.close_export_dialog(cx);
        self.close_subtitle_dialog(cx);
        self.close_sequence_dialog(cx);
        self.close_delete_track_confirm(cx);
        self.close_remux_dialog(cx);
        self.close_metadata_dialog(cx);
        self.close_proxy_dialog(cx);
        self.close_scope_dialog(cx);
        self.close_scenes_dialog(cx);
        self.close_multicam_dialog(cx);
        self.close_concat_dialog(cx);
        self.close_clip_dialog(cx);
        self.close_playlist_import_dialog(cx);
        self.close_sequence_manager_dialog(cx);
        self.close_timecode_dialog(cx);
        self.close_mixer_panel(cx);
        self.project_confirm = None;
        self.show_settings = false;
        self.timeline_menu = None;
        self.menu = None;
        self.menu_bar = None;

        self.progress_dialog = true;
        cx.notify();
    }

    pub(super) fn close_progress_dialog(&mut self, cx: &mut Context<Self>) {
        if self.progress_dialog {
            self.progress_dialog = false;
            cx.notify();
        }
    }

    /// Esc 关面板。列表本身只用鼠标，不抢别的键。
    pub(super) fn on_progress_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if !self.progress_dialog {
            return false;
        }
        if event.keystroke.key == "escape" {
            self.close_progress_dialog(cx);
            return true;
        }
        false
    }

    /// 从某条记录继续：当前就在放这个文件就直接跳，否则换片并从那一秒开始。
    pub(super) fn resume_from_progress(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(entry) = self.progress.get(&path).cloned() else {
            return;
        };
        // 工程模式下播放源是时间线：装载一个文件会把预览顶掉。
        if self.project.is_some() {
            self.flash("先关闭工程，再继续播放文件");
            cx.notify();
            return;
        }
        self.close_progress_dialog(cx);
        // 「正在放这个文件」才直接 seek；引擎空闲（已停止）时那条 seek 没有片子可落，
        // 走下面的重新装载更可靠。
        if !self.snapshot.idle && self.snapshot.path.as_deref() == Some(path.as_path()) {
            self.send(Command::SeekAbsolute(entry.position));
            if self.snapshot.paused {
                self.send(Command::SetPaused(false));
            }
            self.flash(format!("从 {} 继续", format_time(entry.position)));
            cx.notify();
            return;
        }
        if !path.exists() {
            self.flash("这个文件已经不在了，可以删掉这条记录");
            cx.notify();
            return;
        }
        // 让 `load_file` 知道这次要落到哪一秒：它优先读 `pending_start`。
        self.pending_start = Some((path.clone(), entry.position));
        self.flash(format!("从 {} 继续", format_time(entry.position)));
        self.open_paths(vec![path], cx);
    }

    /// 删掉一条记录。当前文件的记录删掉后，界面里的「上次位置」也跟着清掉。
    pub(super) fn forget_progress(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.progress.forget(&path) {
            self.progress.save();
            if self.snapshot.path.as_deref() == Some(path.as_path()) {
                self.progress_seen = None;
            }
        }
        cx.notify();
    }

    pub(super) fn clear_progress(&mut self, cx: &mut Context<Self>) {
        if self.progress.clear() {
            self.progress.save();
            self.progress_seen = None;
            self.flash("已清空播放进度");
        }
        cx.notify();
    }

    /// 设置「打开时自动续播」。
    pub(super) fn toggle_resume_progress(&mut self, cx: &mut Context<Self>) {
        self.settings.resume_progress = !self.settings.resume_progress;
        self.settings.save();
        self.flash(if self.settings.resume_progress {
            "打开时自动续播：开"
        } else {
            "打开时自动续播：关"
        });
        cx.notify();
    }

    pub(super) fn render_progress_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.progress_dialog {
            return None;
        }

        let mut list = div()
            .id("progress-list")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .max_h(px(360.0))
            .overflow_y_scroll();
        if self.progress.is_empty() {
            list = list.child(settings_note(format!(
                "还没有记录：播放超过 {MIN_POSITION:.0} 秒就会记下一条，最多保留 10 条。"
            )));
        }
        for entry in self.progress.entries() {
            let path = entry.path.clone();
            let current = self.snapshot.path.as_deref() == Some(path.as_path());
            let missing = !path.exists();
            let folder = path
                .parent()
                .map(|parent| parent.display().to_string())
                .unwrap_or_default();
            let time = if entry.duration > 0.0 {
                format!(
                    "已看 {} / {}",
                    format_time(entry.position),
                    format_time(entry.duration)
                )
            } else {
                format!("已看 {}", format_time(entry.position))
            };
            let detail = if missing {
                format!("文件已不在：{folder}")
            } else {
                folder
            };
            let resume_path = path.clone();
            let forget_path = path.clone();

            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(6.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .bg(if current { ui::track() } else { surface() })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if missing { text_faint() } else { text() })
                                    .child(format!(
                                        "{}{}",
                                        file_name(&path),
                                        if current { "（正在播放）" } else { "" }
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(if missing { ui::danger() } else { text_faint() })
                                    .child(format!("{time} · {detail}")),
                            ),
                    )
                    .child(settings_button(
                        format!("progress-resume-{}", entry.path.display()),
                        "继续",
                        !missing,
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.resume_from_progress(resume_path.clone(), cx);
                        }),
                    ))
                    .child(settings_button(
                        format!("progress-forget-{}", entry.path.display()),
                        "删除",
                        true,
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.forget_progress(forget_path.clone(), cx);
                        }),
                    )),
            );
        }

        let body = div().flex().flex_col().gap(px(10.0)).child(list).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(settings_note(
                    "打开文件时自动续播可以在「设置 > 播放设置」里关掉；\
                         这里挑的「继续」不受那个开关影响。",
                ))
                .child(settings_button(
                    "progress-clear",
                    "清空全部",
                    !self.progress.is_empty(),
                    cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.clear_progress(cx);
                    }),
                )),
        );

        Some(modal_card(
            "progress-dialog",
            "播放进度",
            body.into_any_element(),
            cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.close_progress_dialog(cx);
            }),
        ))
    }
}
