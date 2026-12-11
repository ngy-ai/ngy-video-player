//! 播放进度：同一个文件最多记十条位置，拖过进度条还能跳回拖动前的那一条。
//!
//! 记录本身在 `crate::progress`（纯数据 + 落盘）。这里只管三件事：
//!
//! 1. 播放中每几秒更新「上一次停留的位置」，暂停 / 换片 / 退出时补一条书签；
//! 2. 跳转（拖进度条、方向键、小窗进度条）之前先把当前位置记一条书签，
//!    这样「拖过去之后想回到拖动前」有地方可回；
//! 3. 「播放 > 播放进度…」列出当前文件的书签，点一条就跳过去，
//!    也可以手工记当前位置、删单条、清空本片或全部。
//!
//! 自动续播（设置里的开关）只决定**打开文件时**要不要跳到上一次停留的位置；
//! 面板里的「跳到这里」是用户的明确指令，即使开关关着也照跳。

use super::*;
use crate::progress::MIN_POSITION;

/// 停留位置变化超过这个秒数才写一次：播放中位置每帧都在动，没必要。
const PROGRESS_STEP: f64 = 5.0;

/// 写盘的最短间隔。记录先进内存，攒够这么久（或暂停、换片、跳转、退出）才落盘。
const PROGRESS_SAVE_INTERVAL: Duration = Duration::from_secs(30);

impl PlayerApp {
    /// 跟随播放更新「上一次停留的位置」；刚暂停时顺手记一条书签。
    ///
    /// 停留位置不占书签名额（每 5 秒更新一次），书签只在暂停、跳转、手工记、
    /// 换片与退出时增加——否则十分钟就能把十条书签全刷成刚看过的位置。
    pub(super) fn track_playback_progress(&mut self) {
        let paused = self.snapshot.paused;
        let was_paused = std::mem::replace(&mut self.progress_paused, paused);
        let Some((path, position)) = self.current_playback_position() else {
            return;
        };
        let duration = self.snapshot.duration;
        let mut dirty = false;
        // 位置没挪动多少就不动记录：否则每一拍都会把这条挪到最前、还让界面重绘。
        if !self
            .progress_seen
            .as_ref()
            .is_some_and(|(seen, at)| seen == &path && (position - at).abs() < PROGRESS_STEP)
        {
            self.progress_seen = Some((path.clone(), position));
            dirty |= self.progress.set_position(&path, position, duration);
        }
        // 停下来那一刻是最值得回看的位置：记一条（1 秒内的书签会自动合并）。
        if paused && !was_paused {
            dirty |= self.progress.add_mark(&path, position, duration);
        }
        // 暂停时立刻落盘（用户可能就此关程序），播放中按间隔摊开。
        if dirty && (paused || self.progress_saved_at.elapsed() >= PROGRESS_SAVE_INTERVAL) {
            self.progress.save();
            self.progress_saved_at = Instant::now();
        }
    }

    /// 跳转之前调用：先把当前位置记一条书签，再发 seek。
    ///
    /// 这就是「拖到别处之后还能回到拖动前」的来源。跳转本身不经过这里
    /// （A-B 循环回跳、工程预览、素材试听都不该产生书签）。
    pub(super) fn remember_before_seek(&mut self) {
        let Some((path, position)) = self.current_playback_position() else {
            return;
        };
        if self
            .progress
            .add_mark(&path, position, self.snapshot.duration)
        {
            // 马上要跳走，这条必须落盘，不能等 30 秒的间隔。
            self.progress.save();
            self.progress_saved_at = Instant::now();
            self.progress_seen = Some((path, position));
        }
    }

    /// 跳转之后告诉进度表「人现在在那儿」：自动续播跟着实际位置走，而不是
    /// 停在跳走前的位置（拖完直接关掉程序时尤其明显）。
    pub(super) fn note_seek_target(&mut self, target: f64) {
        if self.project.is_some() || self.audition.is_some() {
            return;
        }
        let Some(path) = self.snapshot.path.clone() else {
            return;
        };
        if self
            .progress
            .set_position(&path, target, self.snapshot.duration)
        {
            self.progress.save();
            self.progress_saved_at = Instant::now();
            self.progress_seen = Some((path, target));
        }
    }

    /// 当前该记位置的「文件 + 位置」；工程预览、素材试听、空闲时都返回 `None`。
    fn current_playback_position(&self) -> Option<(PathBuf, f64)> {
        // 工程模式里 mpv 放的是预览素材，位置在一条素材里来回跳，那不是「看到哪儿」；
        // 试听原片也一样，属于工作状态而不是观看记录。
        if self.project.is_some() || self.audition.is_some() || self.snapshot.idle {
            return None;
        }
        let path = self.snapshot.path.clone()?;
        let position = self.snapshot.position;
        if !position.is_finite() || position < MIN_POSITION {
            return None;
        }
        Some((path, position))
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

    /// 跳到某条位置：当前就是这个文件就直接 seek，否则换片并落到那一秒。
    pub(super) fn jump_to_progress(
        &mut self,
        path: PathBuf,
        position: f64,
        cx: &mut Context<Self>,
    ) {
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
            // 先记下跳走之前的位置：这样「跳到书签」本身也能再跳回来。
            self.remember_before_seek();
            // 自动续播跟到目标位置，别停在跳走前的地方。
            self.note_seek_target(position);
            self.send(Command::SeekAbsolute(position));
            if self.snapshot.paused {
                self.send(Command::SetPaused(false));
            }
            self.flash(format!("跳到 {}", format_time(position)));
            cx.notify();
            return;
        }
        if !path.exists() {
            self.flash("这个文件已经不在了，可以删掉这条记录");
            cx.notify();
            return;
        }
        // 让 `load_file` 知道这次要落到哪一秒：它优先读 `pending_start`。
        self.pending_start = Some((path.clone(), position));
        self.flash(format!("从 {} 继续", format_time(position)));
        self.open_paths(vec![path], cx);
    }

    /// 手工把当前位置记一条。
    pub(super) fn mark_current_progress(&mut self, cx: &mut Context<Self>) {
        let Some((path, position)) = self.current_playback_position() else {
            self.flash("没有正在播放的文件，或还没播到 5 秒");
            cx.notify();
            return;
        };
        if self
            .progress
            .add_mark(&path, position, self.snapshot.duration)
        {
            self.progress
                .set_position(&path, position, self.snapshot.duration);
            self.progress.save();
            self.progress_seen = Some((path.clone(), position));
            self.flash(format!("已记下 {}", format_time(position)));
        } else {
            self.flash("当前位置太靠前，没有记");
        }
        cx.notify();
    }

    /// 删掉当前文件的某一条位置。
    pub(super) fn forget_progress_mark(
        &mut self,
        path: PathBuf,
        position: f64,
        cx: &mut Context<Self>,
    ) {
        if self.progress.remove(&path, position) {
            self.progress.save();
            if self.snapshot.path.as_deref() == Some(path.as_path()) {
                self.progress_seen = None;
            }
        }
        cx.notify();
    }

    /// 清掉当前文件的全部位置。
    pub(super) fn clear_file_progress(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.progress.clear_file(&path) {
            self.progress.save();
            if self.snapshot.path.as_deref() == Some(path.as_path()) {
                self.progress_seen = None;
            }
            self.flash("已清空这个文件的播放进度");
        }
        cx.notify();
    }

    pub(super) fn clear_all_progress(&mut self, cx: &mut Context<Self>) {
        if self.progress.clear_all() {
            self.progress.save();
            self.progress_seen = None;
            self.flash("已清空全部播放进度");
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

        let current_path = self.snapshot.path.clone();
        let current_name = current_path
            .as_deref()
            .map(file_name)
            .unwrap_or_else(|| "当前没有正在播放的文件".to_string());
        let marks = current_path
            .as_deref()
            .map(|path| self.progress.marks(path))
            .unwrap_or(&[]);
        // 有当前文件就能跳（停止状态下跳会重新装载）；没有文件时列表本来就是空的。
        let can_jump = current_path.is_some();
        let can_mark = !self.snapshot.idle;

        let mut list = div()
            .id("progress-list")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .max_h(px(360.0))
            .overflow_y_scroll();
        if marks.is_empty() {
            list = list.child(settings_note(format!(
                "这个文件还没有位置记录：播放超过 {MIN_POSITION:.0} 秒、或者拖动进度条，都会记下一条。"
            )));
        }
        for mark in marks {
            let position = mark.position;
            let jump_path = current_path.clone().unwrap_or_default();
            let forget_path = current_path.clone().unwrap_or_default();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(6.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .bg(surface())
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
                                    .text_color(text())
                                    .child(format_time(position)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(text_faint())
                                    .child("播放位置"),
                            ),
                    )
                    .child(settings_button(
                        format!("progress-jump-{position}"),
                        "跳到这里",
                        can_jump,
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.jump_to_progress(jump_path.clone(), position, cx);
                        }),
                    ))
                    .child(settings_button(
                        format!("progress-forget-{position}"),
                        "删除",
                        true,
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.forget_progress_mark(forget_path.clone(), position, cx);
                        }),
                    )),
            );
        }

        let clear_file_path = current_path.clone().unwrap_or_default();
        let body = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .text_color(text())
                            .child(current_name),
                    )
                    .child(settings_note(format!(
                        "{} / {} 条",
                        marks.len(),
                        crate::progress::MARKS_PER_FILE
                    ))),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(settings_button(
                        "progress-mark-now",
                        "记下当前位置",
                        can_mark,
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.mark_current_progress(cx);
                        }),
                    ))
                    .child(settings_button(
                        "progress-clear-file",
                        "清空本片",
                        !marks.is_empty(),
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.clear_file_progress(clear_file_path.clone(), cx);
                        }),
                    ))
                    .child(div().flex_1())
                    .child(settings_button(
                        "progress-clear-all",
                        "清空全部",
                        !self.progress.is_empty(),
                        cx.listener(|this, _: &ClickEvent, _window, cx| {
                            this.clear_all_progress(cx);
                        }),
                    )),
            )
            .child(settings_note(
                "拖动进度条、按方向键或在小窗里跳转之前，当前位置都会先记一条，\
                 所以跳过去之后还能从这张表里跳回来；最多保留最近 10 条。",
            ));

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
