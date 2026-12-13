//! Device backend: the shell owns the display through KMS and reads input
//! straight from evdev. Slint is used only as a renderer: it draws, on the
//! GPU (`platform::gpu`, decision 0044) or the CPU, and we decide when to
//! flip.

use crate::app::{DisplayState, Host};
use crate::platform::gpu::{row_rects, GpuWindow, Post, Under};
use crate::platform::video::{PlaneOutcome, VideoLayer};
use crate::platform::Xrgb;
use crate::{services, with_shell, AppWindow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use matte_display::kms::KmsDisplay;
use matte_display::Mode;
use matte_input::{EvdevReader, InputDevice, InputEvent};
use matte_policy::{DisplayPolicy, Keymap, TextMap};
use matte_settings::KeyboardLayout;

enum Event {
    Input(InputEvent),
    /// The remotes, keyboards and controllers in use changed.
    Devices(Vec<InputDevice>),
    Invoke(Box<dyn FnOnce() + Send>),
    Quit,
}

const FPS_SAMPLE: Duration = Duration::from_secs(1);

struct UiFps {
    since: Instant,
    frames: u32,
    displayed: i32,
    label_redraw: bool,
}

impl UiFps {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
            displayed: -1,
            label_redraw: false,
        }
    }

    fn update(&mut self, now: Instant, drew_ui: bool) -> Option<i32> {
        if drew_ui && !std::mem::take(&mut self.label_redraw) {
            self.frames += 1;
        }
        let elapsed = now.duration_since(self.since);
        let fps = if elapsed >= FPS_SAMPLE {
            self.since = now;
            (f64::from(std::mem::take(&mut self.frames)) / elapsed.as_secs_f64()).round() as i32
        } else if self.displayed < 0 {
            0
        } else {
            return None;
        };
        if self.displayed == fps {
            return None;
        }
        self.displayed = fps;
        // Updating the label requests a redraw of its own. Discount one draw
        // so the counter can settle at zero when nothing else is changing.
        self.label_redraw = true;
        Some(fps)
    }
}

struct Proxy(Sender<Event>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Event::Quit)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
    fn invoke_from_event_loop(
        &self,
        f: Box<dyn FnOnce() + Send>,
    ) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Event::Invoke(f))
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

/// What draws the UI.
#[derive(Clone)]
enum Ui {
    /// Slint's software renderer, into a RAM frame.
    Software(Rc<MinimalSoftwareWindow>),
    /// FemtoVG on OpenGL ES.
    Gpu(Rc<GpuWindow>),
}

impl Ui {
    fn window(&self) -> &slint::Window {
        match self {
            Ui::Software(w) => w,
            Ui::Gpu(g) => g.window(),
        }
    }

    fn adapter(&self) -> Rc<dyn WindowAdapter> {
        match self {
            Ui::Software(w) => w.clone(),
            Ui::Gpu(g) => g.clone(),
        }
    }

    fn has_active_animations(&self) -> bool {
        match self {
            Ui::Software(w) => w.has_active_animations(),
            Ui::Gpu(g) => g.has_active_animations(),
        }
    }
}

struct Kms {
    ui: Ui,
    display: Rc<RefCell<KmsDisplay>>,
    /// The frame, in ordinary (cached) memory: Slint renders here, then the
    /// changed rectangles are copied to the scanout buffer. See
    /// `KmsDisplay::present_shadow` for why.
    shadow: RefCell<Vec<Xrgb>>,
    /// Size of `shadow` (the display's, until a resolution change).
    size: Cell<(u32, u32)>,
    blanked: Rc<Cell<bool>>,
    /// Video playing under the UI, see `platform::video`.
    video: Rc<RefCell<Option<VideoLayer>>>,
    /// The UI must be drawn whole into the shadow (video just stopped).
    redraw_all: Rc<Cell<bool>>,
    /// The display refused the video plane for this title.
    planes_refused: Rc<Cell<bool>>,
    /// The GPU can't draw this title's frames: it doesn't compose them.
    gl_refused: Rc<Cell<bool>>,
    layouts: [Option<TextMap>; 3],
    shortcuts: Keymap,
    /// GPU frames: none shown yet; frames, their time and the worst,
    /// since the last report.
    gpu_first: Cell<bool>,
    gpu_stats: Cell<(u32, Duration, Duration)>,
    start: Instant,
    tx: Sender<Event>,
    rx: RefCell<Option<Receiver<Event>>>,
}

impl Platform for Kms {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.ui.adapter())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.tx.clone())))
    }

    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        let rx = self
            .rx
            .borrow_mut()
            .take()
            .ok_or("event loop already ran")?;
        let mut first_frame = true;
        let (mut frames, mut render_total, mut present_total, mut worst) =
            (0u32, Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut ui_fps = None;
        // The GPU's last frame was shown as it is: a frame read back next
        // must be read whole (the RAM copies missed the ones in between).
        let mut scanned_out = false;
        loop {
            slint::platform::update_timers_and_animations();
            let show_ui_fps =
                !self.blanked.get() && with_shell(|s| s.show_ui_fps()).unwrap_or(false);
            if show_ui_fps {
                ui_fps.get_or_insert_with(|| UiFps::new(Instant::now()));
            }

            // A new resolution (Settings > Resolution): new frame size and scale.
            let size = self.display.borrow().size();
            let resized = size != self.size.get();
            if resized {
                self.size.set(size);
                *self.shadow.borrow_mut() = vec![Xrgb(0); (size.0 * size.1) as usize];
                if let Ui::Gpu(g) = &self.ui {
                    if let Err(e) = g.resize(&mut self.display.borrow_mut(), size) {
                        log::error!("gpu: no surface at {}x{}: {e}", size.0, size.1);
                    }
                }
                fit_window(self.ui.window(), size);
            }

            let playing_video = self.video.borrow().is_some();
            let drew_ui = if let (Ui::Gpu(g), false) = (&self.ui, self.blanked.get()) {
                self.gpu_frame(g, resized, &mut scanned_out)
            } else if playing_video && !self.blanked.get() {
                let Ui::Software(window) = &self.ui else {
                    unreachable!("the GPU draws above")
                };
                let width = self.size.get().0 as usize;
                let mut v = self.video.borrow_mut();
                let v = v.as_mut().unwrap();
                let ui = window.draw_if_needed(|renderer| {
                    if resized || v.fresh {
                        renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                        renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                        v.fresh = false;
                    }
                    let region = renderer.render(&mut v.overlay, width);
                    let rects: Vec<(i32, i32, u32, u32)> = region
                        .iter()
                        .map(|(p, s)| (p.x, p.y, s.width, s.height))
                        .collect();
                    v.ui_rendered(&rects);
                });
                self.show_video(v, ui, false);
                ui
            } else if !self.blanked.get() {
                let Ui::Software(window) = &self.ui else {
                    unreachable!("the GPU draws above")
                };
                let width = self.size.get().0 as usize;
                let mut disp = self.display.borrow_mut();
                let redraw_all = self.redraw_all.replace(false);
                window.draw_if_needed(|renderer| {
                    if resized || redraw_all {
                        // Nothing of the old frame is reusable: draw it all.
                        renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                        renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                    }
                    let t = Instant::now();
                    let mut shadow = self.shadow.borrow_mut();
                    let region = renderer.render(&mut shadow, width);
                    let rendered = t.elapsed();
                    let damage: Vec<(i32, i32, u32, u32)> = region
                        .iter()
                        .map(|(p, s)| (p.x, p.y, s.width, s.height))
                        .collect();
                    let px: &[u32] = unsafe {
                        std::slice::from_raw_parts(shadow.as_ptr() as *const u32, shadow.len())
                    };
                    if let Err(e) = disp.present_shadow(px, width, &damage) {
                        log::error!("present failed: {e}");
                    }
                    if t.elapsed() > Duration::from_millis(17) {
                        let area: u64 = damage.iter().map(|d| d.2 as u64 * d.3 as u64).sum();
                        log::debug!(
                            "slow frame: render {rendered:?}, present {:?}, {} rects, {} kpx",
                            t.elapsed() - rendered,
                            damage.len(),
                            area / 1000
                        );
                    }
                    // Frame-time stats, every 120 frames.
                    frames += 1;
                    render_total += rendered;
                    present_total += t.elapsed() - rendered;
                    worst = worst.max(t.elapsed());
                    if frames == 120 {
                        log::info!(
                            "frames: render avg {:?}, present avg {:?}, worst {:?}",
                            render_total / frames,
                            present_total / frames,
                            worst
                        );
                        (frames, render_total, present_total, worst) =
                            (0, Duration::ZERO, Duration::ZERO, Duration::ZERO);
                    }
                    if first_frame {
                        log::info!(
                            "first frame on screen after {:?} (rendered in {:?})",
                            self.start.elapsed(),
                            t.elapsed()
                        );
                        first_frame = false;
                    }
                })
            } else {
                false
            };

            if drew_ui {
                // On screen (presenting waits for the flip): sandboxed apps
                // may draw their next frame, apps drawing with the GPU get
                // back the buffers no longer shown.
                crate::apps::sandbox::presented();
                with_shell(|s| s.apps_presented());
            }

            let fps_update = if show_ui_fps {
                ui_fps
                    .as_mut()
                    .and_then(|fps| fps.update(Instant::now(), drew_ui))
            } else {
                ui_fps.take().map(|_| -1)
            };
            if let Some(fps) = fps_update {
                with_shell(|s| s.set_ui_fps(fps));
            }

            let timeout = if self.ui.has_active_animations() && !self.blanked.get() {
                Duration::ZERO
            } else if playing_video && self.video.borrow().as_ref().is_some_and(|v| v.running()) {
                // Frames are due every few milliseconds; presenting waits
                // for the refresh.
                Duration::from_millis(3)
            } else {
                // Idle, or video paused (or not started): no frame falls
                // due with time. A frame published meanwhile (a seek while
                // paused) comes with `PlayerEvent::Frame`, which wakes the
                // loop like any message.
                slint::platform::duration_until_next_timer_update()
                    .unwrap_or(Duration::from_secs(1))
                    .min(Duration::from_secs(1))
            };
            let timeout = if fps_update.is_some() {
                // The new label needs a redraw even when the UI is idle.
                Duration::ZERO
            } else if let Some(fps) = &ui_fps {
                timeout.min(FPS_SAMPLE.saturating_sub(fps.since.elapsed()))
            } else {
                timeout
            };
            let first = match rx.recv_timeout(timeout) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            // Bring Slint's clock to now before anything changes a property:
            // an animation starts at the clock's time when its property
            // changes, and the clock was last set before this wait (up to a
            // second ago). Without this, a key pressed after a pause starts
            // animations in the past and they jump straight to their end.
            slint::platform::update_timers_and_animations();
            for ev in first.into_iter().chain(rx.try_iter()) {
                match ev {
                    Event::Input(mut i) => {
                        with_shell(|s| {
                            let index = match s.keyboard_layout_for(i.keyboard_device()) {
                                KeyboardLayout::Us => 0,
                                KeyboardLayout::French => 1,
                                KeyboardLayout::German => 2,
                            };
                            if let Some(layout) =
                                self.layouts[index].as_ref().or(self.layouts[0].as_ref())
                            {
                                i.translate_keyboard(layout, &self.shortcuts);
                            }
                            s.input(i);
                        });
                    }
                    Event::Devices(list) => {
                        with_shell(|s| s.update(services::Update::InputDevices(list)));
                    }
                    Event::Invoke(f) => f(),
                    Event::Quit => return Ok(()),
                }
            }
        }
    }
}

impl Kms {
    /// The frame of the video layer due at the coming refresh, with the UI
    /// over it (`ui`: the UI changed): on the video plane, or composed into
    /// the scanout buffer.
    /// How far ahead the frame due is: when the next refresh starts (from
    /// the last page flip); without flips, half a refresh from now.
    fn lead(&self) -> Duration {
        let d = self.display.borrow();
        d.next_vblank()
            .map(|t| t.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|| Duration::from_secs_f64(0.5 / d.info.mode.refresh.max(1.0)))
    }

    /// `gl`: the GPU can compose instead, when the plane refuses a frame.
    fn show_video(&self, v: &mut VideoLayer, ui: bool, gl: bool) {
        let new = v.tick(self.lead());
        if v.planes() && (new || (ui && v.on_plane())) {
            // The frame on the video plane as it is, the UI above.
            let mut disp = self.display.borrow_mut();
            if let PlaneOutcome::Refused(why) = v.present_planes(&mut disp, ui) {
                if gl {
                    // The GPU draws it (next frame); the player goes on.
                    log::info!("video: the display refused the video plane ({why})");
                    v.close(&mut disp);
                    v.use_gl();
                    if let Some(g) = self.gpu() {
                        g.window().request_redraw();
                    }
                    return;
                }
                self.planes_refused.set(true);
                v.close(&mut disp);
                // Black and the UI until the player sends pixels.
                if let Err(e) = disp.present_frame(|px, stride| v.compose(px, stride)) {
                    log::error!("present failed: {e}");
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with_shell(|s| s.video_planes_refused(why));
                });
            }
        } else if new || ui {
            // Straight into the scanout buffer, one pass.
            if let Err(e) = self
                .display
                .borrow_mut()
                .present_frame(|px, stride| v.compose(px, stride))
            {
                log::error!("present failed: {e}");
            }
        }
    }

    /// One frame drawn by the GPU, if one is due: shown as it is, or made
    /// by its final pass where it can't be (the UI plane above video, the
    /// TV in HDR), or, where that can't be had either, read back for the
    /// CPU. Whether the UI was drawn.
    fn gpu_frame(&self, g: &GpuWindow, resized: bool, scanned_out: &mut bool) -> bool {
        let redraw_all = self.redraw_all.replace(false);
        let wanted = g.take_redraw() | resized | redraw_all;
        let width = self.size.get().0;
        let signal = match self.display.borrow().hdr() {
            None => 0,
            Some(matte_display::hdr::Eotf::Pq) => 1,
            Some(matte_display::hdr::Eotf::Hlg) => 2,
        };
        let post = g.can_post();
        // Video composed by the GPU: in SDR shown as drawn, in HDR through
        // the final pass (10-bit).
        let gl = g.can_compose() && g.no_scanout().is_none() && (signal == 0 || post);
        let mut video = self.video.borrow_mut();
        if let Some(v) = video.as_mut() {
            // Pixels, or surfaces no plane takes: the GPU composes them.
            if gl && !v.on_gpu() && (!v.planes() || !self.display.borrow().info.video_planes) {
                v.use_gl();
            }
            if gl && v.on_gpu() {
                let new = v.tick(self.lead());
                let fresh = std::mem::take(&mut v.fresh);
                if !(new || wanted || fresh || resized) {
                    return false;
                }
                // The underlay borrows the layer while Slint draws.
                drop(video);
                let t = Instant::now();
                let mut disp = self.display.borrow_mut();
                let shown = if signal != 0 {
                    g.present_post(&mut disp, Post::Screen { signal }, Under::Video)
                } else {
                    match g.render_composed_and_present(&mut disp) {
                        Ok(()) => true,
                        Err(e) => {
                            log::warn!("gpu: the display can't show the GPU's buffers ({e}); reading frames back");
                            g.refuse_scanout(e);
                            false
                        }
                    }
                };
                drop(disp);
                if let Some(v) = self.video.borrow_mut().as_mut() {
                    v.gl_presented();
                    if !shown {
                        // The next frame goes another way: all of the UI.
                        v.fresh = true;
                    }
                    if let Some(why) = v.take_gl_refused() {
                        // RGB pixels from the player, as when no plane
                        // takes its frames and the GPU can't either.
                        self.planes_refused.set(true);
                        self.gl_refused.set(true);
                        let _ = slint::invoke_from_event_loop(move || {
                            with_shell(|s| s.video_planes_refused(why));
                        });
                    }
                }
                if shown {
                    *scanned_out = true;
                    self.log_frame(t);
                }
                return true;
            }
            if post && v.planes() && self.display.borrow().info.video_planes {
                if let Some(drew) = self.gpu_planes_frame(g, v, wanted || resized, signal) {
                    *scanned_out = true;
                    return drew;
                }
            }
            let all = std::mem::take(&mut v.fresh) || resized || *scanned_out;
            let drew = wanted || all;
            if drew {
                let w = width as usize;
                match g.read_back(all, |y, row| v.set_overlay_row(y * w, row)) {
                    Ok(rows) => v.ui_rendered(&row_rects(&rows, width)),
                    Err(e) => log::error!("gpu: drawing the UI failed: {e}"),
                }
                *scanned_out = false;
            }
            self.show_video(v, drew, gl);
            return drew;
        }
        drop(video);
        if !wanted {
            return false;
        }
        let t = Instant::now();
        let mut disp = self.display.borrow_mut();
        if signal != 0 && post && g.present_post(&mut disp, Post::Screen { signal }, Under::Nothing)
        {
            *scanned_out = true;
            self.log_frame(t);
            return true;
        }
        let readback = disp.hdr().is_some() || g.no_scanout().is_some();
        if !readback {
            match g.render_and_present(&mut disp) {
                Ok(()) => {
                    *scanned_out = true;
                    self.log_frame(t);
                    return true;
                }
                Err(e) => {
                    // Shown through our own buffers from now on.
                    log::warn!(
                        "gpu: the display can't show the GPU's buffers ({e}); reading frames back"
                    );
                    g.refuse_scanout(e);
                }
            }
        }
        let all = std::mem::take(scanned_out) || resized || redraw_all;
        let mut shadow = self.shadow.borrow_mut();
        let w = width as usize;
        let rows = g.read_back(all, |y, row| {
            for (o, p) in shadow[y * w..(y + 1) * w].iter_mut().zip(row) {
                *o = Xrgb((p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32);
            }
        });
        match rows {
            Ok(rows) => {
                let px: &[u32] = unsafe {
                    std::slice::from_raw_parts(shadow.as_ptr() as *const u32, shadow.len())
                };
                if let Err(e) = disp.present_shadow(px, w, &row_rects(&rows, width)) {
                    log::error!("present failed: {e}");
                }
                self.log_frame(t);
                true
            }
            Err(e) => {
                log::error!("gpu: drawing the UI failed: {e}");
                false
            }
        }
    }

    /// Video on its plane, the UI plane's buffer drawn by the GPU's final
    /// pass (the UI over the subtitles, in the HDR signal if the TV is in
    /// one): drawn again when the UI or the subtitles changed, the plane
    /// commit made when that or the frame did. Whether the UI was drawn;
    /// None if the final pass failed (the CPU takes over).
    fn gpu_planes_frame(
        &self,
        g: &GpuWindow,
        v: &mut VideoLayer,
        wanted: bool,
        signal: u8,
    ) -> Option<bool> {
        let new = v.tick(self.lead());
        let fresh = std::mem::take(&mut v.fresh);
        let redraw = wanted || fresh || !v.on_plane() || v.plane_subtitles_changed();
        if !(new || redraw) {
            return Some(false);
        }
        let t = Instant::now();
        let ui = if redraw {
            let mut subtitles = |c: &mut matte_gl::compose::Compositor, size| {
                if let Err(e) = v.gl_draw_subtitles(c, size) {
                    log::warn!("video: the GPU can't draw the subtitles: {e}");
                }
            };
            let r = g.render_post(
                &self.display.borrow(),
                Post::UiPlane { signal },
                Under::With(&mut subtitles),
            );
            match r {
                Ok((b, fence)) => Some((b, fence)),
                Err(e) => {
                    g.refuse_post(e);
                    v.fresh = true;
                    return None;
                }
            }
        } else {
            None
        };
        let (ui, fence) = match ui {
            Some((b, f)) => (Some(b), f),
            None => (None, None),
        };
        let mut disp = self.display.borrow_mut();
        let (outcome, up) =
            v.present_planes_gpu(&mut disp, ui, fence.as_ref().map(std::os::fd::AsFd::as_fd));
        if let Some(b) = ui {
            g.post_done(b.key, up);
        }
        g.give_back(&mut disp);
        match outcome {
            PlaneOutcome::Shown => self.log_frame(t),
            PlaneOutcome::Refused(why) => {
                // The GPU draws it (next frame); the player goes on.
                log::info!("video: the display refused the video plane ({why})");
                v.close(&mut disp);
                v.use_gl();
                g.window().request_redraw();
            }
        }
        Some(redraw)
    }

    /// A GPU frame (drawn at `t`) is on screen: the first one, slow ones
    /// and, every 120, their times are logged.
    fn gpu(&self) -> Option<&GpuWindow> {
        match &self.ui {
            Ui::Gpu(g) => Some(g),
            Ui::Software(_) => None,
        }
    }

    fn log_frame(&self, t: Instant) {
        let took = t.elapsed();
        if self.gpu_first.replace(false) {
            log::info!(
                "first frame on screen after {:?} (drawn by the GPU in {took:?})",
                self.start.elapsed()
            );
        }
        if took > Duration::from_millis(17) {
            log::debug!("slow GPU frame: {took:?}");
        }
        let (n, total, worst) = self.gpu_stats.get();
        let (n, total, worst) = (n + 1, total + took, worst.max(took));
        if n == 120 {
            log::info!(
                "frames: drawn and shown by the GPU in {:?} on average, worst {worst:?}",
                total / n
            );
            self.gpu_stats.set((0, Duration::ZERO, Duration::ZERO));
        } else {
            self.gpu_stats.set((n, total, worst));
        }
    }
}

struct KmsHost {
    display: Rc<RefCell<KmsDisplay>>,
    video: Rc<RefCell<Option<VideoLayer>>>,
    redraw_all: Rc<Cell<bool>>,
    planes_refused: Rc<Cell<bool>>,
    gl_refused: Rc<Cell<bool>>,
    blanked: Rc<Cell<bool>>,
    ui: Ui,
    /// What draws the UI, said in Settings > Diagnostics.
    renderer: String,
    /// Apps' GPU buffers imported, by run and buffer (decision 0044).
    app_images: RefCell<Vec<(u64, u32, matte_gl::compose::RgbaImage)>>,
    /// The last title's video buffers, for the next one.
    spare: RefCell<Option<crate::platform::video::Spare>>,
}

impl KmsHost {
    /// The GPU's final pass lets go of the buffers it no longer needs.
    fn trim_post(&self) {
        if let Ui::Gpu(g) = &self.ui {
            g.trim_post(&mut self.display.borrow_mut());
        }
    }
}

impl Host for KmsHost {
    fn display(&self) -> Option<DisplayState> {
        let d = self.display.borrow();
        let edid = d.info.edid.as_ref();
        Some(DisplayState {
            connector: d.info.connector.clone(),
            tv_name: edid.and_then(|e| e.name.clone()),
            mode: d.info.mode,
            ui_mode: d.ui_mode,
            auto_mode: d.auto_mode,
            offered: d.info.offered.clone(),
            native: d.info.native,
            hdr_pq: edid.is_some_and(|e| e.hdr.pq),
            hdr_hlg: edid.is_some_and(|e| e.hdr.hlg),
            // HDMI VRRmax 0 means "up to the mode's refresh".
            tv_vrr: edid
                .and_then(|e| e.vrr)
                .map(|v| (v.min_hz, v.max_hz.unwrap_or(d.ui_mode.refresh))),
            vrr_capable: d.info.vrr_capable,
            edid: d.info.edid.clone(),
            driver: d.info.driver.clone(),
            render_node: d.info.render_node.clone(),
            ui_renderer: self.renderer.clone(),
            gpu_compose: !self.gl_refused.get()
                && matches!(&self.ui, Ui::Gpu(g) if g.can_compose() && g.no_scanout().is_none()),
            gpu_tone_map: !self.gl_refused.get()
                && matches!(&self.ui, Ui::Gpu(g) if g.can_tone_map() && g.no_scanout().is_none()),
            max_bpc: d.info.max_bpc,
            hdr_metadata: d.info.hdr_metadata,
            video_planes: d.info.video_planes && !self.planes_refused.get(),
        })
    }

    fn set_blank(&self, blank: bool) {
        let mut d = self.display.borrow_mut();
        let r = if blank { d.blank() } else { d.unblank() };
        if let Err(e) = r {
            log::warn!("display: blank={blank} failed: {e}");
        }
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.blanked.set(blank);
        if !blank {
            self.ui.window().request_redraw();
        }
    }

    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String> {
        let mut d = self.display.borrow_mut();
        let target = mode.unwrap_or(d.ui_mode);
        if target == d.info.mode {
            return Ok(());
        }
        let r = d.set_mode(target).map_err(|e| e.to_string());
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        r
    }

    fn set_vrr(&self, on: bool) -> Result<(), String> {
        self.display
            .borrow_mut()
            .set_vrr(on)
            .map_err(|e| e.to_string())
    }

    fn set_hdr(
        &self,
        signal: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> Result<(), String> {
        let r = self
            .display
            .borrow_mut()
            .set_hdr(signal)
            .map_err(|e| e.to_string());
        self.trim_post();
        // New buffers, black: everything is drawn again.
        self.redraw_all.set(true);
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.ui.window().request_redraw();
        r
    }

    fn switch_output(
        &self,
        mode: Option<Mode>,
        hdr: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> (Result<(), String>, Result<(), String>) {
        let (m, h) = self.display.borrow_mut().switch_output(mode, hdr);
        self.trim_post();
        // New buffers, black: everything is drawn again.
        self.redraw_all.set(true);
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.ui.window().request_redraw();
        (m.map_err(|e| e.to_string()), h.map_err(|e| e.to_string()))
    }

    fn app_render_node(&self) -> Option<String> {
        match &self.ui {
            Ui::Gpu(g) if g.can_compose() && g.no_scanout().is_none() => self
                .display
                .borrow()
                .info
                .render_node
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            _ => None,
        }
    }

    fn app_buffer(
        &self,
        generation: u64,
        buffer: u32,
        import: Option<&crate::app::AppBuffer>,
    ) -> Result<slint::Image, String> {
        let Ui::Gpu(g) = &self.ui else {
            return Err("the CPU draws the UI".into());
        };
        let mut images = self.app_images.borrow_mut();
        if let Some(b) = import {
            use std::os::fd::AsFd;
            let planes: Vec<matte_gl::compose::DmabufPlane> = b
                .fds
                .iter()
                .enumerate()
                .map(|(i, fd)| matte_gl::compose::DmabufPlane {
                    fd: fd.as_fd(),
                    offset: b.offsets[i],
                    pitch: b.pitches[i],
                })
                .collect();
            let image = g
                .with_compositor(|c| {
                    c.import_rgba((b.width, b.height), b.fourcc, b.modifier, &planes)
                })
                .ok_or("no compositor")??;
            if let Some(i) = images
                .iter()
                .position(|(gen, buf, _)| (*gen, *buf) == (generation, buffer))
            {
                let (_, _, old) = images.swap_remove(i);
                g.with_compositor(|c| c.release_rgba(old));
            }
            images.push((generation, buffer, image));
        }
        let (_, _, image) = images
            .iter()
            .find(|(gen, buf, _)| (*gen, *buf) == (generation, buffer))
            .ok_or_else(|| format!("buffer {buffer} was never given"))?;
        let size = (image.size.0, image.size.1).into();
        // Safety: the texture lives until the app is gone
        // (forget_app_buffers), and is only drawn by this context.
        Ok(unsafe {
            slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(image.texture(), size)
        }
        .build())
    }

    fn forget_app_buffers(&self, generation: u64) {
        let Ui::Gpu(g) = &self.ui else {
            return;
        };
        let mut images = self.app_images.borrow_mut();
        let (gone, kept): (Vec<_>, Vec<_>) =
            images.drain(..).partition(|(gen, _, _)| *gen == generation);
        *images = kept;
        g.with_compositor(|c| {
            for (_, _, i) in gone {
                c.release_rgba(i);
            }
        });
    }

    fn stream_bounds(&self, rect: [u32; 4]) {
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.set_bounds(rect);
            self.redraw_all.set(true);
        }
    }

    fn video_totals(&self) -> Option<crate::platform::video::FrameTotals> {
        self.video.borrow().as_ref().map(|v| v.totals)
    }

    fn video(&self, path: Option<&str>) {
        let (size, hdr) = {
            let d = self.display.borrow();
            (d.size(), d.hdr())
        };
        // The old frames' plane and framebuffers go first; its buffers are
        // kept for the next title.
        let old = self.video.borrow_mut().take();
        let had = old.is_some();
        if let Some(mut old) = old {
            if let Ui::Gpu(g) = &self.ui {
                g.with_compositor(|c| old.gl_release(c));
            }
            old.close(&mut self.display.borrow_mut());
            *self.spare.borrow_mut() = Some(old.into_spare());
        }
        let layer = path.and_then(|p| {
            match VideoLayer::open(
                std::path::Path::new(p),
                size,
                hdr,
                &mut self.spare.borrow_mut(),
            ) {
                Ok(v) => Some(v),
                Err(e) => {
                    log::error!("video: can't show {p}: {e}");
                    None
                }
            }
        });
        let stopped = layer.is_none() && had;
        *self.video.borrow_mut() = layer;
        if stopped {
            self.trim_post();
        }
        if stopped {
            self.redraw_all.set(true);
        }
        if path.is_none() {
            // The next title may well take the plane.
            self.planes_refused.set(false);
            self.gl_refused.set(false);
        }
        self.ui.window().request_redraw();
    }

    fn set_ui_mode(&self, mode: Mode) -> Result<(), String> {
        let r = self
            .display
            .borrow_mut()
            .set_ui_mode(mode)
            .map_err(|e| e.to_string());
        self.ui.window().request_redraw();
        r
    }
}

/// The UI is designed for 1920x1080: other sizes draw the same layout
/// scaled to fit (2160p at 2x, 720p at 2/3). On a screen that isn't 16:9
/// it sits centred, with black bars (see app.slint).
fn fit_window(window: &slint::Window, (w, h): (u32, u32)) {
    let scale = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(PhysicalSize::new(w, h));
    window.request_redraw();
}

/// The GPU (FemtoVG on OpenGL ES) unless the policy, or the kernel command
/// line (`matte.renderer=`), says the CPU, or the GPU can't: then Slint's
/// software renderer, which draws into one RAM frame (the shadow) that
/// keeps last frame's pixels, so only what changed is redrawn.
fn choose_renderer(policy: &DisplayPolicy, display: &KmsDisplay) -> (Ui, String) {
    use matte_policy::Renderer;
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let wanted = Renderer::from_cmdline(&cmdline).unwrap_or(policy.renderer);
    let software = || Ui::Software(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer));
    if wanted == Renderer::Software {
        log::info!("renderer: the CPU draws the UI (software, as the policy says)");
        return (software(), "CPU · as the policy says".into());
    }
    match GpuWindow::new(display) {
        Ok(g) => {
            log::info!("renderer: the GPU draws the UI ({})", g.describe());
            let what = format!("GPU · {}", g.describe());
            (Ui::Gpu(g), what)
        }
        Err(e) => {
            log::warn!("renderer: the GPU can't draw the UI ({e}); the CPU does");
            (software(), format!("CPU · the GPU can't: {e}"))
        }
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let policy = DisplayPolicy::load()?;
    let card = matte_display::kms::find_card(&policy)
        .ok_or("no DRM device with a connected output that display-modes.toml allows")?;
    // The user's resolution and refresh rate, saved only once they confirmed
    // the TV shows them.
    let settings = matte_settings::Store::open().get().clone();
    let display = KmsDisplay::open(
        &card,
        &policy,
        settings.ui_resolution,
        settings.ui_refresh_hz,
    )?;
    let (w, h) = display.size();
    let display = Rc::new(RefCell::new(display));

    let (ui, renderer) = choose_renderer(&policy, &display.borrow());
    let (tx, rx) = mpsc::channel();
    let blanked = Rc::new(Cell::new(false));
    let video: Rc<RefCell<Option<VideoLayer>>> = Rc::new(RefCell::new(None));
    let redraw_all = Rc::new(Cell::new(false));
    let planes_refused = Rc::new(Cell::new(false));
    let gl_refused = Rc::new(Cell::new(false));
    let layouts = ["text", "text-fr", "text-de"].map(|name| match TextMap::load(name) {
        Ok(map) => Some(map),
        Err(e) => {
            log::warn!("input: {e}");
            None
        }
    });
    let shortcuts = crate::keys::load_optional_keymap("keyboard");
    let keymap = Keymap::load("evdev")?;
    let gamepad = crate::keys::load_optional_keymap("gamepad");
    slint::platform::set_platform(Box::new(Kms {
        ui: ui.clone(),
        display: display.clone(),
        shadow: RefCell::new(vec![Xrgb(0); (w * h) as usize]),
        size: Cell::new((w, h)),
        blanked: blanked.clone(),
        video: video.clone(),
        redraw_all: redraw_all.clone(),
        planes_refused: planes_refused.clone(),
        gl_refused: gl_refused.clone(),
        layouts,
        shortcuts,
        gpu_first: Cell::new(true),
        gpu_stats: Cell::new((0, Duration::ZERO, Duration::ZERO)),
        start: Instant::now(),
        tx: tx.clone(),
        rx: RefCell::new(Some(rx)),
    }))
    .map_err(|e| format!("{e:?}"))?;

    fit_window(ui.window(), (w, h));

    // Input thread: evdev -> actions.
    let input_tx = tx.clone();
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut reader = EvdevReader::new("/dev/input", keymap, gamepad);
            loop {
                let events = reader.next_events();
                let devices = reader.take_devices_changed().map(Event::Devices);
                for ev in devices
                    .into_iter()
                    .chain(events.into_iter().map(Event::Input))
                {
                    if input_tx.send(ev).is_err() {
                        return;
                    }
                }
            }
        })?;

    if let Ui::Gpu(g) = &ui {
        // Video the GPU composes, drawn under the UI in Slint's frame.
        let video = video.clone();
        g.set_underlay(move |c, size| {
            let Ok(mut v) = video.try_borrow_mut() else {
                return;
            };
            if let Some(v) = v.as_mut() {
                if let Err(e) = v.gl_draw(c, size) {
                    log::warn!("video: the GPU can't draw this frame: {e}");
                }
            }
        });
    }
    matte_app::fonts::load();
    let app = AppWindow::new()?;
    // Grain against banding where the GPU draws (issue #99). The CPU
    // renderer goes without: blending it over every redrawn pixel would
    // cost frames there.
    if matches!(&ui, Ui::Gpu(_)) {
        app.set_grain(super::grain());
    }
    app.show()?;
    let host = Rc::new(KmsHost {
        display,
        video,
        redraw_all,
        planes_refused,
        gl_refused,
        blanked,
        ui,
        renderer,
        app_images: RefCell::new(Vec::new()),
        spare: RefCell::new(None),
    });
    crate::start(
        &app,
        services::Services::start(crate::service_sink()),
        host,
        Some(Duration::from_millis(1200)),
    );
    let r = app.run();
    crate::with_shell(|s| s.flush_settings());
    r?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_counter_settles_at_zero_when_only_its_label_redraws() {
        let start = Instant::now();
        let mut fps = UiFps::new(start);
        assert_eq!(fps.update(start, false), Some(0));
        assert_eq!(fps.update(start + Duration::from_millis(10), true), None);
        for n in 1..=25 {
            assert_eq!(
                fps.update(start + Duration::from_millis(n * 30), true),
                None
            );
        }
        let report = start + Duration::from_millis(1250);
        assert_eq!(fps.update(report, false), Some(20));
        assert_eq!(fps.update(report, true), None);
        assert_eq!(fps.update(report + FPS_SAMPLE, false), Some(0));
        assert_eq!(fps.update(report + FPS_SAMPLE, true), None);
        assert_eq!(fps.update(report + 2 * FPS_SAMPLE, false), None);
    }
}
