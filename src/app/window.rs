//! 窗口形态：全屏、迷你窗、置顶。

use super::*;

impl PlayerApp {
    pub(super) fn toggle_fullscreen(&mut self, window: &mut Window) {
        window.toggle_fullscreen();
        // 进出全屏时平台会重排窗口层级，之前设过的置顶可能被清掉；下一帧重设一次。
        self.on_top_applied = false;
        // 全屏里不画菜单栏和右侧面板，替它们弹出来的下拉也跟着收掉：
        // 留着一个开着的菜单，退出全屏时它又会原地冒出来。
        self.menu = None;
        self.menu_bar = None;
        self.item_menu = None;
        self.tab_menu = None;
        self.panel_menu = None;
        self.timeline_menu = None;
        // 控制条先亮一下再按 `CONTROLS_IDLE` 淡出：用户看得见「已经全屏了」，
        // 而不是画面无声无息地变大。
        self.poke();
    }

    // -- 小窗 --------------------------------------------------------------

    pub(super) fn toggle_mini(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mini_visible(self.mini.is_none(), window, cx);
        cx.notify();
    }

    pub(super) fn set_mini_visible(
        &mut self,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if visible {
            self.open_mini(window, cx);
        } else {
            self.dismiss_mini(cx);
        }
    }

    /// 进入小窗模式：另开一个置顶小窗口放画面，然后把主窗口收起来。
    ///
    /// 之所以不是「把主窗口缩小」：缩小之后播放列表、控制条、菜单栏全得挤进
    /// 几百像素里，等于换一种难用，而且窗口尺寸剧变会让 mpv 反复重设渲染目标。
    /// 弹一个独立小窗，主窗口的一切状态原样保留，还原是瞬时的。
    pub(super) fn open_mini(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mini.is_some() {
            return;
        }
        // 上一轮还原可能还没来得及走到 `mini_closed`；新会话必须从「没在还原」起步，
        // 否则主窗口下一次意外变可见会被当成我们自己发起的还原而放过去。
        self.main_restoring = false;

        // 小窗模式与全屏互斥：不可见的主窗口停在全屏状态没有意义，
        // 还原回来还会落在一个说不清是全屏还是窗口的中间态。
        //
        // 退出全屏是**异步**的（gpui 在自己的任务里改窗口样式），收起主窗口因此
        // 也得等它落地，见 `hide_main_when_windowed`。
        let leaving_fullscreen = window.is_fullscreen();
        // 记下来，等还原时把全屏还回去（见 `mini_closed`）。
        self.mini_restore_fullscreen = leaving_fullscreen;
        if leaving_fullscreen {
            window.toggle_fullscreen();
        }

        let screen = self.screen_bounds(window, cx);
        let width = self.mini_width(screen);
        let height = width / self.mini_aspect();
        let origin = self.mini_origin(screen, width, height);

        // 窗口一建出来就会立刻画第一帧，那时 `self` 还被可变借用着，
        // 所以初始状态要在这里先算好带进去，而不是让小窗自己去读。
        let state = self.mini_state();
        // 置顶与否跟着上次的图钉走。建窗口时带上的初始层级随窗口类型而定，
        // 所以两个方向都交给小窗第一帧的 `sync_on_top` 统一下发。
        let on_top = self.settings.mini_on_top;
        let app = cx.weak_entity();
        let mut opened: Option<Entity<MiniPlayer>> = None;
        // 建窗口的回调里要把视图句柄传出来，所以借用而不是 move 进去。
        let slot = &mut opened;
        let handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    origin,
                    size(px(width), px(height)),
                ))),
                // `titlebar: None` 在 Windows 后端等价于 `hide_title_bar = true`，
                // 也就是**不要系统标题栏**，正好是小窗要的样子；标题改由悬浮条自己画。
                // 注意 `Some(TitlebarOptions { appears_transparent: false })` 是反过来的，
                // 那个值会让系统把非客户区加回来。
                titlebar: None,
                // 小窗模式下任务栏上只该有一条，而且那一条必须属于小窗：主窗口马上
                // 会被藏起来（它那一条跟着消失），用户点任务栏时系统要还原的正好是
                // 小窗本身。主窗口只最小化时做不到这一点——点的是主窗口那一条，
                // 系统会先把它翻出来，那一帧就是闪烁。
                //
                // 藏不起来（macOS / Linux）时主窗口只能最小化，那边就退回工具窗口：
                // 不然任务栏会同时出现两条同一个应用的记录。
                kind: if platform::window::can_hide() {
                    WindowKind::Normal
                } else {
                    WindowKind::PopUp
                },
                // 主窗口马上要收起来，键盘必须落在小窗上。
                focus: true,
                is_resizable: true,
                window_min_size: Some(size(px(MINI_MIN_WIDTH), px(90.0))),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| MiniPlayer::new(app, state, on_top, screen, cx));
                // 小窗没有任务栏入口时（macOS / Linux，它只是工具窗口）才需要这层兜底：
                // 系统把它收走就等于把播放器藏没了，屏幕上什么都不剩。见 `recall`。
                //
                // 反过来，Windows 上小窗自己就是任务栏那一条，收起只是普通的「最小化」，
                // 点一下就回来。这时再去把它拉回前台，就是在跟用户抢手势：点任务栏
                // 最小化会自己弹回来，「显示桌面」之后它又冒出来——两样都只能是闪烁。
                if !platform::window::can_hide() {
                    view.update(cx, |_mini, cx| {
                        cx.observe_window_visibility(window, |mini, visibility, window, cx| {
                            mini.recall(visibility, window, cx);
                        })
                        .detach();
                    });
                }
                *slot = Some(view.clone());
                view
            },
        );

        match handle {
            Ok(handle) => {
                self.mini = opened;
                self.mini_window = Some(handle);
                // 主窗口被释放（用户关了主窗口）时，小窗也要跟着关：
                // 播放器状态只有主窗口那一份，留一个没人驱动的空窗口在屏幕上
                // 既不能操作，也没有别的办法关掉。
                let this = cx.entity();
                if let Some(view) = &self.mini {
                    let app = this.clone();
                    view.update(cx, |_mini, cx| {
                        cx.observe_release_in(&this, window, |mini, _app, _window, cx| {
                            mini.app_gone = true;
                            cx.notify();
                        })
                        .detach();
                        // 主窗口每次 notify 之后小窗自己拉一份状态。方向必须是这个：
                        // 小窗的按钮回调正跑在 `MiniPlayer` 的 update 里，主窗口若
                        // 反过来 push，就会把它 lease 第二次而 panic。
                        cx.observe(&app, |mini, app, cx| mini.pull_state(&app, cx))
                            .detach();
                    });
                }
                // 小窗不管是被系统关闭按钮关掉的、还是自己点 X 关的，都会走到这里；
                // 界面侧的引用统一在这收尾，否则再按一次 T 就是去关一个已经关掉的窗口。
                let id = handle.window_id();
                let this = cx.weak_entity();
                cx.on_window_closed(move |cx, closed| {
                    if closed != id {
                        return;
                    }
                    if let Some(this) = this.upgrade() {
                        this.update(cx, |app, cx| app.mini_closed(cx));
                    }
                })
                .detach();
                // 先把小窗显示出来，再收起主窗口：反过来的话有一瞬间屏幕上什么都没有。
                // 收起用「藏」而不是最小化：最小化的主窗口仍然在任务栏上挂着一条，
                // 点它时系统会先把主窗口还原、再交给我们按回去，中间那一帧躲不掉。
                // 藏起来连那一条都没有，任务栏上只剩小窗（见 `platform::window::can_hide`）。
                if leaving_fullscreen {
                    self.hide_main_when_windowed(cx);
                } else if !platform::window::hide(window) {
                    window.minimize_window();
                }
                self.flash("小窗：开");
            }
            Err(error) => {
                log_error!("打开小窗失败: {error:#}");
                // 没进小窗，就别把「还原后要回全屏」这个意图留在身上。
                self.mini_restore_fullscreen = false;
                self.flash("打开小窗失败");
            }
        }
    }

    /// 收起主窗口，但要等它真的退出全屏之后再收。
    ///
    /// gpui 的 `toggle_fullscreen` 是异步的：进全屏时它把当时的**整份**窗口样式存下来，
    /// 退出时再原样写回 `GWL_STYLE`。那份样式是窗口可见时取的，里面带着 `WS_VISIBLE`，
    /// 于是紧接着执行的 `SW_HIDE` 会被这次样式还原撤销——主窗口重新出现在屏幕上，而
    /// 这一下「变可见」并不发 `WM_SHOWWINDOW`，可见性观察者也收不到回调，最后就是
    /// 主窗口和小窗同时留在屏幕上。
    ///
    /// 收起因此排到 `is_fullscreen()` 翻成 false 之后。平台的退出全屏任务先入队，
    /// 正常情况下这里第一轮就已经退干净了；轮询只是为了不依赖那个先后顺序。
    fn hide_main_when_windowed(&mut self, cx: &mut Context<Self>) {
        let handle = self.main_window;
        cx.spawn(async move |this, cx| {
            // 上限一秒：窗口没退出全屏（比如平台那条路径压根没走）也照收不误——
            // 「两个窗口同时可见」比「停在全屏状态」严重得多。
            for _ in 0..60 {
                let windowed = cx
                    .update_window(handle, |_root, window, _cx| !window.is_fullscreen())
                    .unwrap_or(true);
                if windowed {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
            // 期间用户已经回到主窗口（Esc / 还原按钮），这时再收就等于把窗口藏没了。
            let Some(app) = this.upgrade() else {
                return;
            };
            if !cx.read_entity(&app, |app, _| app.mini.is_some() && !app.main_restoring) {
                return;
            }
            let _ = cx.update_window(handle, |_root, window, _cx| {
                if !platform::window::hide(window) {
                    window.minimize_window();
                }
            });
        })
        .detach();
    }

    /// 让主窗口重新可见（并回到前台）。这是「还原」的核心一步。
    ///
    /// 走 `update_window` 而不是 `WindowHandle::update`：后者会把 `PlayerApp` 再 lease
    /// 一次，而这个方法本身就跑在 `PlayerApp` 的借用里，会直接 panic。
    pub(super) fn reactivate_main(&mut self, cx: &mut Context<Self>) {
        // 这次「主窗口变可见」是我们自己要的，别让可见性观察者又把它收回去。
        self.main_restoring = true;
        self.reveal_main(cx);
    }

    /// 把主窗口放回屏幕：最小化过的还原、藏起来的显示。不碰 `main_restoring`，
    /// 由调用方决定这次可见要不要让观察者放行。
    ///
    /// gpui 的 `activate_window` 只做线程内的激活，不会把窗口抬到别的进程之上，
    /// 还原后主窗口会停在别的应用后面，所以 Windows 上走自己的实现：那里按窗口
    /// 当前状态挑 `SW_RESTORE`（最小化过）或 `SW_SHOW`（藏起来过）。
    fn reveal_main(&mut self, cx: &mut Context<Self>) {
        let handle = self.main_window;
        let _ = cx.update_window(handle, |_root, window, _cx| {
            if !platform::window::bring_to_front(window) {
                window.activate_window();
            }
        });
    }

    /// 把前台交还给小窗。
    ///
    /// 主窗口不知怎么又变可见时（藏不起来的那两个平台上是「用户点了任务栏」），
    /// 这里紧跟着把小窗抬回最前，让这个手势最终落在小窗上，而不是把主窗口翻出来。
    pub(super) fn focus_mini(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.mini_window else {
            return;
        };
        let handle: AnyWindowHandle = handle.into();
        let _ = cx.update_window(handle, |_root, window, _cx| {
            if !platform::window::bring_to_front(window) {
                window.activate_window();
            }
        });
    }

    /// 让小窗自己关掉。引用与偏好由 `mini_closed` 收尾。
    ///
    /// 不只置一个 `dismissed` 等小窗下一次 render：它可能正被系统藏着
    /// （macOS / X11 上被别的窗口盖住、或者最小化），绘制不跑，主窗口就永远
    /// 等不到 `mini_closed` 里的 `reveal_main`，最后变成「一个窗口都不剩」。
    /// 所以这里直接移除窗口，只把「等到下一轮」留给租借：当前 `PlayerApp`
    /// 还借着自己，`on_window_closed` 回调里的 `this.update` 会二次租借而 panic。
    pub(super) fn dismiss_mini(&mut self, cx: &mut Context<Self>) {
        let Some(mini) = self.mini.clone() else {
            return;
        };
        // 关闭前把最后量到的宽度与位置收进偏好：`mini_closed` 里不再回头读小窗，
        // 那时它可能正被这次窗口更新租借着。
        let (width, pos) = {
            let mini = mini.read(cx);
            (mini.last_width, mini.last_pos)
        };
        if width >= MINI_MIN_WIDTH && (width - self.settings.mini_width).abs() >= 1.0 {
            self.settings.mini_width = width;
        }
        if let Some(pos) = pos {
            let pos = [pos.0, pos.1];
            if self.settings.mini_pos != Some(pos) {
                self.settings.mini_pos = Some(pos);
            }
        }
        mini.update(cx, |mini, cx| {
            if mini.dismissed {
                return;
            }
            mini.dismissed = true;
            cx.notify();
        });
        let Some(handle) = self.mini_window else {
            return;
        };
        let handle: AnyWindowHandle = handle.into();
        cx.spawn(async move |_this, cx| {
            let _ = cx.update_window(handle, |_root, window, _cx| window.remove_window());
        })
        .detach();
    }

    /// 小窗关掉之后的收尾。窗口已经销毁，这里清界面侧的引用，并把主窗口放回来。
    pub(super) fn mini_closed(&mut self, cx: &mut Context<Self>) {
        // 宽度与位置在两条主动关闭路径（`dismiss_mini` / `restore_to_main`）里
        // 已经先交给偏好；被系统关掉的窗口也有 `remember_*` 的 defer 写过。
        // 这里不再回头读小窗：关闭是同步的，此刻它可能正被窗口更新租借着。
        self.mini = None;
        self.mini_window = None;
        // 小窗没了，主窗口的可见性重新回到「用户说了算」，下一次变可见照常处理。
        // 这里不用置 `main_restoring`：小窗已经不是 `Some`，观察者本来就只放行。
        self.main_restoring = false;
        // 小窗可能是被系统关掉的（Alt+F4、任务管理器），也可能自己消失了。主窗口
        // 这时多半还藏着——播放器不能以「一个窗口都没有」的样子留在后台，既看不见
        // 也没法操作。把它放回来，任务栏那一条也就跟着回来了。
        self.reveal_main(cx);
        // 从全屏进的小窗：还原时把全屏还回去，否则用户会觉得自己按了 T 就丢了全屏。
        // 进出全屏都是异步的，这里只发起请求，不手动改窗口样式。
        if self.mini_restore_fullscreen {
            self.mini_restore_fullscreen = false;
            let handle = self.main_window;
            let _ = cx.update_window(handle, |_root, window, _cx| {
                if !window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            });
        }
        self.settings.save();
        self.flash("小窗：关");
    }

    /// 小窗要显示的那点状态，见 `MiniState`。
    pub(super) fn mini_state(&self) -> MiniState {
        MiniState {
            title: if self.snapshot.media_title.is_empty() {
                SharedString::from("小窗")
            } else {
                SharedString::from(self.snapshot.media_title.clone())
            },
            position: self.progress_value(),
            duration: self.snapshot.duration,
            playing: !self.snapshot.paused,
            volume: self.snapshot.volume,
            muted: self.snapshot.muted,
            empty: self.playlist().is_empty(),
            items: self.playlist().len(),
            loop_mode: self.settings.loop_mode,
            speed: self.snapshot.speed,
            subtitle: self.snapshot.selected_track(TrackKind::Subtitle).is_some(),
            has_subtitle: !self.snapshot.track(TrackKind::Subtitle).is_empty(),
            audio_only: self.snapshot.playing_without_video(),
        }
    }

    /// 小窗拖进度条：直接跳到某一秒。
    pub(super) fn seek_to(&mut self, position: f64, cx: &mut Context<Self>) {
        self.remember_before_seek();
        self.note_seek_target(position);
        self.send(Command::SeekAbsolute(position));
        self.poke();
        cx.notify();
    }

    /// 小窗音量滑块。
    pub(super) fn set_volume_from_ui(&mut self, volume: f64, cx: &mut Context<Self>) {
        if self.snapshot.muted && volume > 0.0 {
            self.snapshot.muted = false;
            self.send(Command::SetMuted(false));
        }
        self.set_volume(volume);
        cx.notify();
    }

    /// 新小窗的左上角：用户拖过就按记下的屏幕比例还原，没拖过就落在右下角
    /// 留出边距（底部多留一段给任务栏 / Dock，否则小窗会压在它上面）。
    fn mini_origin(&self, screen: Bounds<Pixels>, width: f32, height: f32) -> Point<Pixels> {
        if let Some([rx, ry]) = self.settings.mini_pos {
            return point(
                px(mini::origin_for_ratio(
                    f32::from(screen.origin.x),
                    f32::from(screen.size.width),
                    width,
                    rx,
                )),
                px(mini::origin_for_ratio(
                    f32::from(screen.origin.y),
                    f32::from(screen.size.height),
                    height,
                    ry,
                )),
            );
        }
        point(
            screen.origin.x + screen.size.width - px(width) - px(MINI_MARGIN),
            screen.origin.y + screen.size.height - px(height) - px(MINI_BOTTOM_MARGIN),
        )
    }

    /// 小窗宽度。用户拖过就按拖过的来，但最多占屏幕宽的 40%——
    /// 换到更小的屏幕上时，别让「小窗」变成半个桌面。
    pub(super) fn mini_width(&self, screen: Bounds<Pixels>) -> f32 {
        mini::mini_width(self.settings.mini_width, f32::from(screen.size.width))
    }

    /// 小窗的高宽比：跟着画面设置走，旋转 90/270 度时长宽互换。
    pub(super) fn mini_aspect(&self) -> f32 {
        let ratio = self
            .settings
            .video_aspect
            .ratio()
            .unwrap_or_else(|| self.snapshot.aspect());
        mini::mini_aspect(ratio, self.settings.video_rotate.swaps_axes())
    }

    /// 新窗口该落在哪块屏幕上：跟着主窗口所在的那块，多屏时不会跑到别处。
    pub(super) fn screen_bounds(&self, window: &Window, cx: &App) -> Bounds<Pixels> {
        window
            .display(cx)
            .or_else(|| cx.primary_display())
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(720.0))))
    }

    /// 置顶由「偏好」和「当前播放状态」共同决定。
    pub(super) fn wants_on_top(&self) -> bool {
        match self.settings.on_top {
            OnTop::Never => false,
            // 暂停、空载、放完都不算「正在播」——这时还压着别的窗口只会碍事。
            OnTop::Playing => !self.snapshot.idle && !self.snapshot.paused,
            OnTop::Always => true,
        }
    }

    /// 期望值和上次下发的值不一致时才动窗口层级。
    ///
    /// 放到 `window.defer` 里执行：`SetWindowPos` 会同步派发窗口消息，在渲染途中
    /// 改 Z 序有重入风险，等这一帧收尾再做最稳。
    pub(super) fn sync_on_top(&mut self, window: &Window, cx: &mut Context<Self>) {
        let want = self.wants_on_top();
        if want == self.on_top_applied {
            return;
        }
        self.on_top_applied = want;
        window.defer(cx, move |window, _cx| {
            if !platform::topmost::set(window, want) {
                log_warn!("窗口置顶未生效：当前窗口系统不支持");
            }
        });
    }

    pub(super) fn set_on_top(&mut self, mode: OnTop) {
        if self.settings.on_top == mode {
            return;
        }
        self.settings.on_top = mode;
        // 这是「下次启动也照这个策略」的偏好，不能等窗口关闭才落盘。
        self.settings.save();
        self.flash(format!("置顶：{}", mode.label()));
    }

    // -- 画面设置 ----------------------------------------------------------
}

/// 窗口被关掉之前该做什么。
#[derive(Debug, PartialEq, Eq)]
enum CloseAction {
    /// 没有未保存改动：直接放行。
    Allow,
    /// 先问一句「保存 / 不保存 / 取消」，这一次先别关。
    Ask,
    /// 已经有对话框在等用户：既不放行，也不再叠一个。
    Wait,
}

/// `waiting` 是「已经有一个框在等用户回答」：原生文件选择框，或应用内的未保存确认。
fn close_action(modified: bool, waiting: bool) -> CloseAction {
    if !modified {
        CloseAction::Allow
    } else if waiting {
        CloseAction::Wait
    } else {
        CloseAction::Ask
    }
}

/// 给窗口挂上「关闭前确认」。
///
/// 标题栏的 × 以前是直接结束进程，未保存的东西只能靠 `.autosave` 事后捞回来。
/// gpui 0.9 起有 `on_window_should_close`，可以在这里拦一下：返回 `false` 就不关，
/// 然后把菜单「退出」那条确认路径复用一遍（保存 / 不保存 / 取消）。
///
/// 回调里不能阻塞，所以「拦截」和「弹框」分两步：先返回 `false`，再用 `defer`
/// 把确认流程排到下一轮循环——此刻 `PlayerApp` 正被 `read` 借着，改不了字段。
pub(super) fn guard_window_close(player: Entity<PlayerApp>, window: &mut Window, cx: &mut App) {
    let handle = player.downgrade();
    window.on_window_should_close(cx, move |_window, cx| {
        let Some(player) = handle.upgrade() else {
            // 实体已经没了：没什么好确认的。
            return true;
        };
        let app = player.read(cx);
        let waiting = app.dialog_open || app.project_confirm.is_some();
        match close_action(app.project_modified(), waiting) {
            CloseAction::Allow => true,
            CloseAction::Wait => false,
            CloseAction::Ask => {
                let player = handle.clone();
                cx.defer(move |cx| {
                    let _ = player.update(cx, |this, cx| {
                        this.request_project_action(AfterSaveConfirm::Quit, cx);
                    });
                });
                false
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 没有未保存改动就直接放行() {
        assert_eq!(close_action(false, false), CloseAction::Allow);
        // 就算正开着别的对话框，没改动也不拦。
        assert_eq!(close_action(false, true), CloseAction::Allow);
    }

    #[test]
    fn 有未保存改动要先问() {
        assert_eq!(close_action(true, false), CloseAction::Ask);
    }

    #[test]
    fn 已经有对话框时不叠第二个也不放行() {
        assert_eq!(close_action(true, true), CloseAction::Wait);
    }
}
