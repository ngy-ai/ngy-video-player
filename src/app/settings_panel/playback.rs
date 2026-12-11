//! 设置窗口 ·「播放」页：循环模式与置顶策略。
//!
//! 这两项都是「下次打开播放器也该照这个来」的偏好，控制条和「视图」菜单里也有快捷
//! 入口；设置窗口这一份是为了让「所有会记住的选择」有一个能一次看完的地方。

use super::super::*;

impl PlayerApp {
    pub(super) fn playback_page(
        &self,
        on_top_supported: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loop_rows: Vec<AnyElement> = [LoopMode::Off, LoopMode::All, LoopMode::One]
            .into_iter()
            .enumerate()
            .map(|(index, mode)| {
                engine_option(
                    format!("settings-loop-{index}"),
                    mode.label().to_string(),
                    None,
                    self.settings.loop_mode == mode,
                    cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.set_loop(mode, cx);
                    }),
                )
            })
            .collect();

        // 置顶要拿原生窗口句柄：Wayland 没给普通窗口留这个能力，只能换成一句说明。
        let on_top_rows: Vec<AnyElement> = if on_top_supported {
            OnTop::ALL
                .into_iter()
                .enumerate()
                .map(|(index, mode)| {
                    engine_option(
                        format!("settings-on-top-{index}"),
                        mode.label().to_string(),
                        None,
                        self.settings.on_top == mode,
                        cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.set_on_top(mode);
                            cx.notify();
                        }),
                    )
                })
                .collect()
        } else {
            vec![settings_note("当前窗口系统不支持置顶")]
        };

        // 剪辑预览用不用代理：只影响预览，导出永远走原片，所以放在这里当性能开关。
        let proxy_row = picture_option(
            "settings-preview-proxy",
            "剪辑预览自动使用代理",
            self.settings.preview_proxy,
            true,
            cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.toggle_preview_proxy();
                cx.notify();
            }),
        );
        let auto_proxy_row = picture_option(
            "settings-auto-proxy",
            "导入后自动为大素材补齐代理",
            self.settings.auto_proxy,
            true,
            cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.toggle_auto_proxy();
                cx.notify();
            }),
        );

        let safe_area_row = picture_option(
            "settings-safe-area",
            "预览显示字幕安全框",
            self.settings.show_safe_area,
            true,
            cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.toggle_safe_area(cx);
            }),
        );

        // 进度记录本身一直在更新，这里关掉的只是「打开文件时自动跳过去」。
        let resume_row = picture_option(
            "settings-resume-progress",
            "打开文件时从上次进度继续",
            self.settings.resume_progress,
            true,
            cx.listener(|this, _: &ClickEvent, _window, cx| {
                this.toggle_resume_progress(cx);
            }),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(option_group("循环模式", loop_rows))
            .child(option_group("窗口置顶", on_top_rows))
            .child(option_group("播放进度", vec![resume_row]))
            .child(option_group(
                "剪辑预览",
                vec![proxy_row, auto_proxy_row, safe_area_row],
            ))
            .child(settings_note("都跟着偏好保存，下次启动照这个状态来。"))
            .child(settings_note(
                "同一个视频最多记 10 条位置（拖动进度条前会自动记一条），\
                 「播放 > 播放进度…」里可以手工跳回任意一条；上面这个开关只决定打开文件时\
                 要不要自动跳到最近的一条。",
            ))
            .child(settings_note(
                "素材比序列大、旁边又有 `<原名>.proxy.mp4` 时，预览改放代理；导出不受影响。\
                 自动补齐是后台串行跑一条队列，进度在素材库底栏，随时可以取消。",
            ))
            .child(settings_note(
                "字幕安全框只在工程预览里画动作 90% / 字幕 80% 两圈参考线，帮着把文字放进安全区域；\
                 不进导出成片、不进截图。也可以从「视图 > 字幕安全框」开关。",
            ))
            .into_any_element()
    }
}
