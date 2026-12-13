//! Video under the UI.
//!
//! While something plays, the player's frames (the ring of
//! `matte_media::video`) are the bottom layer and the UI is drawn over them:
//! Slint renders into a transparent overlay (it still only redraws what
//! changed), and at each refresh the frame that is due by the media clock
//! is written into the scanout buffer in one pass, the overlay blended over
//! it only on the rows where the UI paints something (the controls, a
//! toast, a dialog). Those rows are blended in a cached row buffer: the
//! scanout buffer is write-combined, never read back. Nothing is composed
//! when neither the frame nor the UI changed.
//!
//! While the TV is in HDR the frames are 10-bit (XRGB2101010) in its
//! signal, and the UI, which is SDR, is converted into it
//! (`matte_display::hdr::SdrInHdr`) when Slint redraws it, not for every
//! frame: blending is then integer arithmetic.
//!
//! Where the GPU draws the UI, the frame is drawn under it by the GPU
//! instead when no plane shows it (decision 0044): the pixels uploaded, or
//! the decoder's surface imported and converted (HDR tone-mapped) by a
//! shader, the subtitles over it ([`VideoLayer::gl_draw`]). While the TV
//! is in HDR, the GPU's final pass puts them in a 10-bit buffer as they are
//! (in the signal already) and converts the UI over them. When a plane
//! shows the frame, the GPU draws the UI plane's buffer too, the UI over
//! the subtitles ([`VideoLayer::gl_draw_subtitles`],
//! [`VideoLayer::present_planes_gpu`]): no pixel of the UI goes through the
//! CPU.
//!
//! A ring of plane frames (decision 0017) holds no pixels: each frame is a
//! decoder surface of the player, a DMA-BUF taken from it with
//! `pidfd_getfd` and made a framebuffer once, put on the video plane as it
//! is. The UI goes on the plane above, converted into that plane's buffer
//! only on the rows that changed, over the frame's subtitles (a layer the
//! player draws into the ring when they change). If the display refuses a frame there,
//! the layer says so ([`PlaneOutcome::Refused`]) and composes black and the
//! UI until the player sends pixels again.

use slint::platform::software_renderer::PremultipliedRgbaColor;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};
use matte_display::hdr::{Eotf, SdrInHdr};
use matte_display::kms::{Dmabuf, GpuBuffer, KmsDisplay, Placement, UiPlane, VideoFb};
use matte_media::video::{mono_ns, Encoding, Kind, Pick, Ring, SubtitleLayer};

const CLEAR: PremultipliedRgbaColor = PremultipliedRgbaColor {
    red: 0,
    green: 0,
    blue: 0,
    alpha: 0,
};

pub struct VideoLayer {
    ring: Ring,
    bounds: Option<[u32; 4]>,
    /// The UI, premultiplied RGBA, at the screen's size.
    pub overlay: Vec<PremultipliedRgbaColor>,
    /// Rows where the overlay has something.
    rows: Vec<bool>,
    width: usize,
    height: usize,
    shown: Option<usize>,
    /// One row being blended (cached memory).
    row: Vec<u32>,
    /// The overlay must be drawn whole (just started).
    pub fresh: bool,
    stats: (u64, u64, Instant),
    /// Since the start: frames shown, dropped, and the summed lateness of
    /// shown frames at the moment they were picked (µs).
    pub totals: FrameTotals,
    /// The TV's HDR signal: frames are 10-bit in it, the UI is converted.
    hdr: Option<SdrInHdr>,
    /// In HDR: the UI converted into the signal, premultiplied 10-bit
    /// (XRGB2101010; alpha is the overlay's), kept up to date as Slint
    /// redraws, and the colours converted so far (a UI has few).
    ui_hdr: Vec<u32>,
    colours: ColourCache,
    /// Plane rings: the player's process, the surfaces made framebuffers
    /// (for table generation `table_gen`), the placements the display took.
    pidfd: Option<OwnedFd>,
    table_gen: u64,
    imported: Vec<Option<VideoFb>>,
    accepted: Vec<Accepted>,
    /// Rows of the UI plane's two buffers still to be written (bit 0 and 1:
    /// the buffer drawn into on even and odd UI presents).
    ui_dirty: Vec<u8>,
    ui_parity: usize,
    /// The video plane is in use (frames went up that way).
    on_plane: bool,
    /// The subtitles in the UI plane's buffers (under the UI).
    subtitles: Option<SubtitleLayer>,
    /// The display refused this ring's frames: compose without them.
    refused: bool,
    /// Composed by the GPU (decision 0044): the surfaces imported for it
    /// (for table generation `gl_gen`), what the textures hold (the slot
    /// and time of the pixels, the subtitles).
    gl: bool,
    gl_surfaces: Vec<Option<matte_gl::compose::Surface>>,
    gl_gen: u64,
    gl_pixels: Option<(usize, i64)>,
    gl_subs: Option<SubtitleLayer>,
    /// The GPU can't draw the player's surfaces (why): the player is to
    /// send pixels ([`Self::take_gl_refused`]).
    gl_refused: Option<String>,
}

/// A kind of picture the display took on its video plane: format, table
/// generation, source and screen rectangles.
type Accepted = (u32, u64, [u32; 4], (i32, i32, u32, u32));

/// What showing a plane frame came to.
pub enum PlaneOutcome {
    /// Up on the plane (or nothing new to show).
    Shown,
    /// The display won't take these frames on its plane, for this reason.
    Refused(String),
}

/// How frames reached the screen, for the information panel.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTotals {
    pub shown: u64,
    pub dropped: u64,
    pub late_us_sum: u64,
}

/// A finished layer's big buffers (the UI at the screen's size, and in
/// the HDR signal), kept for the next title: at 4K each is 33 MB to
/// allocate and clear again.
#[derive(Default)]
pub struct Spare {
    overlay: Vec<PremultipliedRgbaColor>,
    ui_hdr: Vec<u32>,
}

// Scale both edges so adjoining rectangles round to the same pixel.
fn placed(
    bounds: Option<[u32; 4]>,
    dst: (i32, i32, u32, u32),
    screen: (u32, u32),
) -> (i32, i32, u32, u32) {
    let Some([x, y, w, h]) = bounds else {
        return dst;
    };
    let axis = |p: u32, n: u32, sz: u32| {
        let edge = |v: u32| (v * sz + 5000) / 10000;
        let start = edge(p).min(sz.saturating_sub(1));
        (start, (edge(p + n) - start).max(1))
    };
    let (left, width) = axis(x, w, screen.0);
    let (top, height) = axis(y, h, screen.1);
    // The player has already aspect-fitted the video to the full output.
    let scale = |p: i32, n: u32, s: u32| (p as f64 * n as f64 / s as f64).round() as i32;
    (
        left as i32 + scale(dst.0, width, screen.0),
        top as i32 + scale(dst.1, height, screen.1),
        scale(dst.2 as i32, width, screen.0).max(1) as u32,
        scale(dst.3 as i32, height, screen.1).max(1) as u32,
    )
}

#[test]
fn app_bounds_preserve_letterboxing() {
    assert_eq!(
        placed(
            Some([5000, 0, 5000, 5000]),
            (0, 120, 3840, 1920),
            (3840, 2160)
        ),
        (1920, 60, 1920, 960)
    );
    assert_eq!(
        placed(None, (10, 20, 800, 400), (1920, 1080)),
        (10, 20, 800, 400)
    );
}

impl VideoLayer {
    pub fn set_bounds(&mut self, rect: [u32; 4]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 || x.saturating_add(w) > 10000 || y.saturating_add(h) > 10000 {
            return;
        }
        self.bounds = (rect != [0, 0, 10000, 10000]).then_some(rect);
        self.fresh = true;
    }

    /// Show the ring at `path`, reusing `spare`'s buffers when they are of
    /// the screen's size (their old contents don't matter: the layer
    /// starts `fresh`, so all of the UI is drawn again before it is read).
    pub fn open(
        path: &Path,
        (w, h): (u32, u32),
        hdr: Option<Eotf>,
        spare: &mut Option<Spare>,
    ) -> std::io::Result<Self> {
        let ring = Ring::open(path)?;
        // The player's DMA-BUFs are taken from its process.
        let pidfd = match ring.kind() {
            Kind::Planes => {
                let pid = ring
                    .owner_pid()
                    .ok_or_else(|| std::io::Error::other("no player process in the ring's path"))?;
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Some(unsafe { OwnedFd::from_raw_fd(fd as i32) })
            }
            Kind::Pixels => None,
        };
        log::info!(
            "video: showing {} from {} ({:?}, screen {w}x{h}{})",
            if pidfd.is_some() {
                "GPU frames on a display plane"
            } else {
                "frames"
            },
            path.display(),
            ring.size(),
            hdr.map(|e| format!(", {e:?} signal")).unwrap_or_default()
        );
        let n = w as usize * h as usize;
        let Spare { overlay, ui_hdr } = spare.take().unwrap_or_default();
        let overlay = if overlay.len() == n {
            overlay
        } else {
            vec![CLEAR; n]
        };
        // Kept while SDR too (unused then), for the next HDR title.
        let ui_hdr = if ui_hdr.len() == n || (hdr.is_none() && !ui_hdr.is_empty()) {
            ui_hdr
        } else if hdr.is_some() {
            vec![0; n]
        } else {
            Vec::new()
        };
        Ok(Self {
            ring,
            bounds: None,
            overlay,
            rows: vec![false; h as usize],
            width: w as usize,
            height: h as usize,
            shown: None,
            row: vec![0; w as usize],
            fresh: true,
            stats: (0, 0, Instant::now()),
            totals: FrameTotals::default(),
            ui_hdr,
            colours: ColourCache::new(),
            hdr: hdr.map(SdrInHdr::new),
            pidfd,
            table_gen: u64::MAX,
            imported: Vec::new(),
            accepted: Vec::new(),
            ui_dirty: vec![0b11; h as usize],
            ui_parity: 0,
            on_plane: false,
            subtitles: None,
            refused: false,
            gl: false,
            gl_surfaces: Vec::new(),
            gl_gen: u64::MAX,
            gl_pixels: None,
            gl_subs: None,
            gl_refused: None,
        })
    }

    /// The big buffers, for the next title (after `close`).
    pub fn into_spare(mut self) -> Spare {
        Spare {
            overlay: std::mem::take(&mut self.overlay),
            ui_hdr: std::mem::take(&mut self.ui_hdr),
        }
    }

    /// The display was reset (mode, signal, blanking): the video plane went
    /// back to the UI, and the UI plane's buffers are new.
    pub fn display_reset(&mut self) {
        self.fresh = true;
        self.on_plane = false;
    }

    /// The media clock runs: frames fall due with time (not paused, not
    /// waiting for the first frame).
    pub fn running(&self) -> bool {
        self.ring.clock().rate != 0
    }

    /// Frames go on the video plane (a plane ring the display hasn't
    /// refused, not composed by the GPU).
    pub fn planes(&self) -> bool {
        self.pidfd.is_some() && !self.refused && !self.gl
    }

    /// The GPU composes these frames (and the UI over them) from now on.
    pub fn use_gl(&mut self) {
        if !self.gl {
            log::info!(
                "video: {} composed by the GPU",
                if self.pidfd.is_some() {
                    "the decoder's surfaces"
                } else {
                    "frames"
                }
            );
        }
        self.gl = true;
        self.refused = false;
        self.on_plane = false;
    }

    pub fn on_gpu(&self) -> bool {
        self.gl
    }

    /// The frame due, under the UI, by the GPU (in Slint's frame, before
    /// the UI): `screen` is the frame's size.
    pub fn gl_draw(
        &mut self,
        c: &mut matte_gl::compose::Compositor,
        screen: (u32, u32),
    ) -> Result<(), String> {
        use matte_gl::compose::{Frame, Subtitles, YuvDraw};
        let Some(slot) = self.shown else {
            return Ok(());
        };
        let encoding = |e| match e {
            Encoding::Bt601 => 0,
            Encoding::Bt709 => 1,
            Encoding::Bt2020 => 2,
        };
        if self.pidfd.is_none() {
            let pts = self.ring.pts_ns(slot);
            let new = self.gl_pixels != Some((slot, pts));
            self.gl_pixels = Some((slot, pts));
            let (w, h) = self.ring.size();
            if let Some(f) = self.ring.yuv_pixels(slot) {
                // HDR for the shader to convert and tone-map, the
                // subtitles a layer over it.
                let (transfer, tone, peak) = f.hdr;
                let draw = YuvDraw {
                    src: [0, 0, w, h],
                    dst: placed(self.bounds, (0, 0, w, h), screen),
                    encoding: encoding(f.encoding),
                    full_range: f.full_range,
                    transfer,
                    tone,
                    peak_nits: peak as f32,
                };
                let subs = f.subtitles.map(|l| Subtitles {
                    pixels: self.ring.subtitle_buffer(l.buffer as usize),
                    stride: self.ring.stride(),
                    rows: l.rows,
                    new: new || self.gl_subs != Some(l),
                });
                self.gl_subs = f.subtitles;
                let r = c.draw(
                    screen,
                    Some(&Frame::Packed {
                        size: (w, h),
                        stride: self.ring.stride(),
                        pixels: self.ring.frame(slot),
                        new,
                        draw,
                    }),
                    subs,
                );
                if let Err(e) = &r {
                    self.gl_refused.get_or_insert_with(|| e.clone());
                }
                return r;
            }
            return c.draw(
                screen,
                Some(&Frame::Bgrx {
                    dst: placed(self.bounds, (0, 0, w, h), screen),
                    size: (w, h),
                    stride: self.ring.stride(),
                    pixels: self.ring.frame(slot),
                    new,
                    // In HDR, the player's pixels are in the signal.
                    deep: self.hdr.is_some(),
                }),
                None,
            );
        }
        let f = self.ring.plane_frame(slot);
        let i = f.surface as usize;
        if let Err(e) = self.gl_surface(c, i) {
            self.gl_refused.get_or_insert_with(|| e.clone());
            return Err(e);
        }
        let draw = YuvDraw {
            src: f.src,
            dst: placed(self.bounds, f.dst, screen),
            encoding: encoding(f.encoding),
            full_range: f.full_range,
            transfer: f.hdr.map_or(0, |h| h.0),
            tone: f.hdr.map_or(0, |h| h.1),
            peak_nits: f.hdr.map_or(1000.0, |h| h.2 as f32),
        };
        let subs = f.subtitles.map(|l| {
            let new = self.gl_subs != Some(l);
            Subtitles {
                pixels: self.ring.subtitle_buffer(l.buffer as usize),
                stride: self.ring.stride(),
                rows: l.rows,
                new,
            }
        });
        self.gl_subs = f.subtitles;
        let surface = self.gl_surfaces[i].as_ref().expect("imported above");
        c.draw(screen, Some(&Frame::Yuv(surface, draw)), subs)
    }

    /// The subtitles of the frame on the video plane, for the GPU's UI
    /// plane buffer (under the UI): what [`Self::plane_subtitles_changed`]
    /// compares with from now on.
    pub fn gl_draw_subtitles(
        &mut self,
        c: &mut matte_gl::compose::Compositor,
        screen: (u32, u32),
    ) -> Result<(), String> {
        let Some(slot) = self.shown.filter(|_| self.pidfd.is_some()) else {
            return Ok(());
        };
        let layer = self.ring.plane_frame(slot).subtitles;
        self.subtitles = layer;
        let Some(l) = layer else {
            return Ok(());
        };
        let new = self.gl_subs != Some(l);
        self.gl_subs = Some(l);
        let subs = matte_gl::compose::Subtitles {
            pixels: self.ring.subtitle_buffer(l.buffer as usize),
            stride: self.ring.stride(),
            rows: l.rows,
            new,
        };
        c.draw(screen, None, Some(subs))
    }

    /// The frame due has other subtitles than the UI plane's buffer.
    pub fn plane_subtitles_changed(&self) -> bool {
        self.shown
            .filter(|_| self.pidfd.is_some())
            .is_some_and(|slot| self.ring.plane_frame(slot).subtitles != self.subtitles)
    }

    /// Surface `i` of the player's table imported for the compositor, the
    /// first time it is drawn. A new table lets go of the older ones.
    fn gl_surface(&mut self, c: &mut matte_gl::compose::Compositor, i: usize) -> Result<(), String> {
        use matte_gl::compose::DmabufPlane;
        let (gen, table) = self.ring.surfaces();
        if gen != self.gl_gen {
            for s in self.gl_surfaces.drain(..).flatten() {
                c.release(s);
            }
            self.gl_gen = gen;
        }
        if self.gl_surfaces.len() < table.len() {
            self.gl_surfaces.resize_with(table.len(), || None);
        }
        if self.gl_surfaces.get(i).is_some_and(|s| s.is_some()) {
            return Ok(());
        }
        let s = *table
            .get(i)
            .ok_or_else(|| format!("surface {i} isn't in the player's table"))?;
        if s.modifier >> 56 == MOD_VENDOR_BROADCOM {
            // The Pis' decoders (decision 0045): a plane shows these, the
            // shader's plane-by-plane import can't read them.
            return Err(format!(
                "the GPU can't draw {} in Broadcom's SAND layout",
                fourcc_name(s.fourcc)
            ));
        }
        if s.planes < 2 {
            return Err(format!("{} in {} plane", fourcc_name(s.fourcc), s.planes));
        }
        let pidfd = self.pidfd.as_ref().ok_or("not a plane ring")?;
        let fds = take_fds(pidfd, &s.fds[..2])?;
        let surface = c.import(
            (s.width, s.height),
            s.fourcc,
            s.modifier,
            [0, 1].map(|p| DmabufPlane {
                fd: fds[p].as_fd(),
                offset: s.offsets[p],
                pitch: s.pitches[p],
            }),
        )?;
        self.gl_surfaces[i] = Some(surface);
        Ok(())
    }

    /// Why the GPU can't draw the player's surfaces, once: the player is
    /// then asked for pixels, as when the display refuses its plane.
    pub fn take_gl_refused(&mut self) -> Option<String> {
        self.gl_refused.take()
    }

    /// The GPU's frame with this one is on screen: the plane frames before
    /// it are free for the player.
    pub fn gl_presented(&mut self) {
        if let (Some(slot), true) = (self.shown, self.pidfd.is_some()) {
            self.ring.release_shown_except(slot);
        }
    }

    /// Let go of the surfaces imported for the compositor (before the
    /// layer goes).
    pub fn gl_release(&mut self, c: &mut matte_gl::compose::Compositor) {
        for s in self.gl_surfaces.drain(..).flatten() {
            c.release(s);
        }
    }

    /// The plane shows frames now: the UI goes over them on its own plane.
    pub fn on_plane(&self) -> bool {
        self.on_plane
    }

    /// The framebuffer of surface `i` of the player's table, made the first
    /// time it is shown. A new table (the player's decoder started again)
    /// lets go of the older ones.
    fn video_fb(
        &mut self,
        disp: &mut KmsDisplay,
        i: usize,
    ) -> Result<matte_display::kms::Placement, String> {
        let (gen, table) = self.ring.surfaces();
        if gen != self.table_gen {
            for f in self.imported.drain(..).flatten() {
                disp.release_video(f);
            }
            self.table_gen = gen;
        }
        let s = *table
            .get(i)
            .ok_or_else(|| format!("surface {i} isn't in the player's table"))?;
        if self.imported.len() < table.len() {
            self.imported.resize_with(table.len(), || None);
        }
        if self.imported[i].is_none() {
            let pidfd = self.pidfd.as_ref().ok_or("not a plane ring")?;
            let fds = take_fds(pidfd, &s.fds[..(s.planes as usize).min(4)])?;
            let fds: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
            let d = Dmabuf {
                width: s.width,
                height: s.height,
                fourcc: s.fourcc,
                modifier: s.modifier,
                planes: s.planes,
                offsets: s.offsets,
                pitches: s.pitches,
            };
            let fb = disp
                .import_video(&fds, &d)
                .map_err(|e| format!("{}: {e}", fourcc_name(s.fourcc)))?;
            self.imported[i] = Some(fb);
        }
        let f = self.ring.plane_frame(self.shown.ok_or("no frame")?);
        Ok(Placement {
            fb: self.imported[i].as_ref().unwrap().handle(),
            src: f.src,
            dst: placed(self.bounds, f.dst, (self.width as u32, self.height as u32)),
            encoding: match f.encoding {
                Encoding::Bt601 => 0,
                Encoding::Bt709 => 1,
                Encoding::Bt2020 => 2,
            },
            full_range: f.full_range,
        })
    }

    /// Put the current frame on the video plane and the UI over it (`ui`:
    /// the UI was drawn again since the last time), and wait for the
    /// screen. The frames shown before it are free for the player then.
    pub fn present_planes(&mut self, disp: &mut KmsDisplay, ui: bool) -> PlaneOutcome {
        match self.plane_commit(disp, None, |v, disp| v.cpu_ui_plane(disp, ui)) {
            Ok(Some(UiPlane::New)) => {
                self.ui_parity ^= 1;
                PlaneOutcome::Shown
            }
            Ok(_) => PlaneOutcome::Shown,
            Err(why) => self.refuse(why),
        }
    }

    /// The same with the UI plane's buffer drawn by the GPU: `ui`, a new
    /// one, or the one shown (None), and the fence its drawing ends with.
    /// Whether `ui` went up: if not, the caller has it back.
    pub fn present_planes_gpu(
        &mut self,
        disp: &mut KmsDisplay,
        ui: Option<GpuBuffer>,
        fence: Option<BorrowedFd<'_>>,
    ) -> (PlaneOutcome, bool) {
        let plane = ui.map_or(UiPlane::Same, UiPlane::Gpu);
        match self.plane_commit(disp, fence, |_, _| Ok(plane)) {
            Ok(Some(_)) => (PlaneOutcome::Shown, ui.is_some()),
            Ok(None) => (PlaneOutcome::Shown, false),
            Err(why) => (self.refuse(why), false),
        }
    }

    /// The current frame on the video plane, with what `ui` says of the
    /// UI plane (and the fence a new GPU buffer of it waits for), and wait
    /// for the screen. None if there is no frame yet; why the display
    /// refused, if it did.
    fn plane_commit(
        &mut self,
        disp: &mut KmsDisplay,
        ui_fence: Option<BorrowedFd<'_>>,
        ui: impl FnOnce(&mut Self, &mut KmsDisplay) -> Result<UiPlane, String>,
    ) -> Result<Option<UiPlane>, String> {
        let Some(slot) = self.shown else {
            return Ok(None);
        };
        if self.ring.plane_frame(slot).hdr.is_some() {
            return Err("HDR to tone-map, which a plane can't".into());
        }
        let surface = self.ring.plane_frame(slot).surface as usize;
        let placement = self.video_fb(disp, surface)?;
        // Each new kind of picture (format, size, place) is tried first.
        let fourcc = self
            .ring
            .surfaces()
            .1
            .get(surface)
            .map(|s| s.fourcc)
            .unwrap_or(0);
        let key = (fourcc, self.table_gen, placement.src, placement.dst);
        if !self.accepted.contains(&key) {
            if let Err(e) = disp.test_planes(&placement) {
                return Err(format!(
                    "{} {}x{} to {}x{}: {e}",
                    fourcc_name(fourcc),
                    placement.src[2],
                    placement.src[3],
                    placement.dst.2,
                    placement.dst.3
                ));
            }
            log::info!(
                "video: {} {}x{} on the video plane at {}x{}+{}+{}",
                fourcc_name(fourcc),
                placement.src[2],
                placement.src[3],
                placement.dst.2,
                placement.dst.3,
                placement.dst.0,
                placement.dst.1
            );
            self.accepted.push(key);
        }
        let ui_plane = ui(self, disp)?;
        disp.present_planes(&placement, ui_plane, ui_fence)
            .map_err(|e| format!("commit: {e}"))?;
        self.on_plane = true;
        self.ring.release_shown_except(slot);
        Ok(Some(ui_plane))
    }

    /// The UI plane drawn by the CPU: the rows of the overlay (and the
    /// subtitles under it) that changed, into its back buffer; off when
    /// nothing of either shows.
    fn cpu_ui_plane(&mut self, disp: &mut KmsDisplay, ui: bool) -> Result<UiPlane, String> {
        let slot = self.shown.ok_or("no frame")?;
        if !self.on_plane {
            // The UI plane's buffers start clear: all of the UI goes in.
            self.ui_dirty.fill(0b11);
            self.ui_parity = 0;
        }
        // Other subtitles: their rows and the old ones' change.
        let subtitles = self.ring.plane_frame(slot).subtitles;
        if subtitles != self.subtitles {
            for l in [self.subtitles, subtitles].into_iter().flatten() {
                let end = (l.rows.1 as usize).min(self.height);
                for d in &mut self.ui_dirty[(l.rows.0 as usize).min(end)..end] {
                    *d = 0b11;
                }
            }
            self.subtitles = subtitles;
        }
        let visible = self.subtitles.is_some() || self.rows.iter().any(|&r| r);
        Ok(if !visible {
            UiPlane::Off
        } else if ui
            || !self.on_plane
            || self.ui_dirty.iter().any(|d| d & (1 << self.ui_parity) != 0)
        {
            self.draw_ui_plane(disp)
                .map_err(|e| format!("no UI plane buffer: {e}"))?;
            UiPlane::New
        } else {
            UiPlane::Same
        })
    }

    /// The rows of the UI (over the subtitles) that changed since this
    /// buffer was last drawn, into the UI plane's back buffer (ARGB8888,
    /// premultiplied).
    fn draw_ui_plane(&mut self, disp: &mut KmsDisplay) -> std::io::Result<()> {
        let bit = 1u8 << self.ui_parity;
        let (px, stride) = disp.ui_plane_buffer()?;
        let w = self.width.min(stride);
        let sub_stride = self.ring.stride() / 4;
        let subs = self.subtitles.map(|l| {
            let b = self.ring.subtitle_buffer(l.buffer as usize);
            (l.rows, unsafe {
                std::slice::from_raw_parts(b.as_ptr() as *const u32, b.len() / 4)
            })
        });
        for y in 0..self.height.min(px.len() / stride.max(1)) {
            if self.ui_dirty[y] & bit == 0 {
                continue;
            }
            self.ui_dirty[y] &= !bit;
            let out = &mut px[y * stride..y * stride + w];
            let sub = subs
                .filter(|(rows, _)| (rows.0 as usize..rows.1 as usize).contains(&y))
                .map(|(_, b)| &b[y * sub_stride..y * sub_stride + w.min(sub_stride)]);
            match (self.rows[y], sub) {
                (false, None) => out.fill(0),
                (false, Some(s)) => out[..s.len()].copy_from_slice(s),
                (true, sub) => {
                    let ov = &self.overlay[y * self.width..y * self.width + w];
                    let hdr = self
                        .hdr
                        .is_some()
                        .then(|| &self.ui_hdr[y * self.width..y * self.width + w]);
                    for (x, (o, p)) in out.iter_mut().zip(ov).enumerate() {
                        let ui = match hdr {
                            Some(h) => argb_from10(h[x], p.alpha),
                            None => argb(p),
                        };
                        *o = match sub.and_then(|s| s.get(x)) {
                            Some(&s) if s != 0 => over(ui, s),
                            _ => ui,
                        };
                    }
                }
            }
        }
        Ok(())
    }

    fn refuse(&mut self, why: String) -> PlaneOutcome {
        self.refused = true;
        PlaneOutcome::Refused(why)
    }

    /// Before the layer goes: the video plane gives way to the UI (black
    /// until it is drawn again), and every framebuffer is let go of.
    pub fn close(&mut self, disp: &mut KmsDisplay) {
        for f in self.imported.drain(..).flatten() {
            disp.release_video(f);
        }
        if let Err(e) = disp.leave_planes() {
            log::warn!("display: can't leave the video plane: {e}");
        }
        self.on_plane = false;
    }

    /// A row of the UI drawn by the GPU and read back (premultiplied RGBA),
    /// into the overlay from pixel `at` on. Then [`Self::ui_rendered`].
    pub fn set_overlay_row(&mut self, at: usize, row: &[[u8; 4]]) {
        let end = (at + row.len()).min(self.overlay.len());
        for (o, p) in self.overlay[at.min(end)..end].iter_mut().zip(row) {
            *o = PremultipliedRgbaColor {
                red: p[0],
                green: p[1],
                blue: p[2],
                alpha: p[3],
            };
        }
    }

    /// Slint redrew these rectangles (x, y, w, h) of the overlay.
    pub fn ui_rendered(&mut self, region: &[(i32, i32, u32, u32)]) {
        for &(_, y, _, h) in region {
            let y0 = y.max(0) as usize;
            let y1 = (y.max(0) as usize + h as usize).min(self.height);
            for row in y0..y1 {
                let px = &self.overlay[row * self.width..(row + 1) * self.width];
                self.rows[row] = px.iter().any(|p| p.alpha != 0);
                self.ui_dirty[row] = 0b11;
                if let Some(conv) = &self.hdr {
                    let out = &mut self.ui_hdr[row * self.width..(row + 1) * self.width];
                    for (o, p) in out.iter_mut().zip(px) {
                        *o = if p.alpha == 0 {
                            0
                        } else {
                            self.colours.premultiplied10(conv, p)
                        };
                    }
                }
            }
        }
    }

    /// Take the frame due at the coming refresh (`lead` from now). True if
    /// it's a new one.
    pub fn tick(&mut self, lead: Duration) -> bool {
        let clock = self.ring.clock();
        let now = clock.at(mono_ns() + lead.as_nanos() as i64);
        let new = match self.ring.pick(now, clock.rate == 0) {
            Pick::Show { slot, dropped } => {
                self.shown = Some(slot);
                // Plane frames the display refused never go up: the older
                // ones are free at once, or the player would run out.
                if self.pidfd.is_some() && self.refused {
                    self.ring.release_shown_except(slot);
                }
                self.stats.0 += 1;
                self.stats.1 += dropped as u64;
                self.totals.shown += 1;
                self.totals.dropped += dropped as u64;
                // How long after its time this frame goes up (at the refresh).
                let pts = self.ring.pts_ns(slot);
                if clock.rate != 0 {
                    self.totals.late_us_sum += ((now - pts).max(0) / 1000) as u64;
                }
                true
            }
            Pick::Keep => false,
        };
        if self.stats.2.elapsed() > Duration::from_secs(10) {
            log::info!(
                "video: {} frames shown, {} dropped (late) in the last 10 s",
                self.stats.0,
                self.stats.1
            );
            self.stats = (0, 0, Instant::now());
        }
        new
    }

    /// The current frame with the UI over it, into `dst` (the screen,
    /// `stride` pixels a row). Each pixel of `dst` is written once and
    /// never read.
    pub fn compose(&mut self, dst: &mut [u32], stride: usize) {
        let (vw, vh) = self.ring.size();
        let (vw, vh) = (vw as usize, vh as usize);
        let src_stride = self.ring.stride();
        // A plane ring has no pixels: black under the UI. Nor has a frame
        // in Y'CbCr for the GPU (the GPU stopped composing for this title:
        // the player sends RGB from the next frame on).
        let frame = self
            .shown
            .filter(|&i| self.ring.kind() == Kind::Pixels && self.ring.yuv_pixels(i).is_none())
            .map(|i| self.ring.frame(i));
        let w = self.width.min(stride);
        let rows = self.height.min(dst.len() / stride.max(1));
        let n = vw.min(w);
        let target = self.bounds.map(|b| {
            let size = (self.width as u32, self.height as u32);
            let (x, y, w, h) = placed(Some(b), (0, 0, size.0, size.1), size);
            (x as usize, y as usize, w as usize, h as usize)
        });
        for y in 0..rows {
            // The picture's row (none before the first frame, or below a
            // ring of another size during a mode change).
            let sy = match target {
                Some((_, top, _, h)) if (top..top + h).contains(&y) => (y - top) * vh / h,
                Some(_) => vh,
                None => y,
            };
            let src: Option<&[u32]> = match frame {
                Some(f) if sy < vh => Some(unsafe {
                    std::slice::from_raw_parts(f[sy * src_stride..].as_ptr() as *const u32, n)
                }),
                _ => None,
            };
            let out = &mut dst[y * stride..y * stride + w];
            if target.is_none() && !self.rows[y] {
                match src {
                    Some(s) => {
                        out[..n].copy_from_slice(s);
                        out[n..].fill(0);
                    }
                    None => out.fill(0),
                }
                continue;
            }
            let row = &mut self.row[..w];
            match src {
                Some(s) if target.is_some() && n > 0 => {
                    let (left, _, width, _) = target.unwrap();
                    row.fill(0);
                    for (i, pixel) in row.iter_mut().skip(left).take(width).enumerate() {
                        *pixel = s[i * n / width];
                    }
                }
                Some(s) => {
                    row[..n].copy_from_slice(s);
                    row[n..].fill(0);
                }
                None => row.fill(0),
            }
            let ov = &self.overlay[y * self.width..y * self.width + w];
            if self.hdr.is_some() {
                // The UI already in the signal: an integer mix.
                let ui = &self.ui_hdr[y * self.width..y * self.width + w];
                for ((o, p), &c) in row.iter_mut().zip(ov).zip(ui) {
                    *o = match p.alpha {
                        0 => *o,
                        255 => c,
                        a => {
                            let k = 255 - a as u32;
                            let v = *o;
                            let mix = |shift: u32| {
                                (((c >> shift) & 0x3ff) + (((v >> shift) & 0x3ff) * k + 127) / 255)
                                    .min(1023)
                                    << shift
                            };
                            mix(20) | mix(10) | mix(0)
                        }
                    };
                }
                out.copy_from_slice(row);
                continue;
            }
            for (o, p) in row.iter_mut().zip(ov) {
                match p.alpha {
                    0 => {}
                    255 => *o = (p.red as u32) << 16 | (p.green as u32) << 8 | p.blue as u32,
                    a => {
                        let k = 255 - a as u32;
                        let v = *o;
                        let mix = |ov: u8, shift: u32| {
                            (ov as u32 + (((v >> shift) & 0xff) * k + 127) / 255).min(255) << shift
                        };
                        *o = mix(p.red, 16) | mix(p.green, 8) | mix(p.blue, 0);
                    }
                }
            }
            out.copy_from_slice(row);
        }
    }
}

/// DRM_FORMAT_MOD_VENDOR_BROADCOM: the top byte of a SAND modifier.
const MOD_VENDOR_BROADCOM: u64 = 0x07;

/// A premultiplied SDR UI pixel for the UI plane: ARGB8888.
fn argb(p: &PremultipliedRgbaColor) -> u32 {
    (p.alpha as u32) << 24 | (p.red as u32) << 16 | (p.green as u32) << 8 | p.blue as u32
}

/// A UI pixel already in the HDR signal (premultiplied XRGB2101010) for
/// the UI plane: ARGB8888, the signal's top 8 bits (the UI is SDR content,
/// banding-free at that depth).
fn argb_from10(c: u32, a: u8) -> u32 {
    (a as u32) << 24 | ((c >> 22) & 0xff) << 16 | ((c >> 12) & 0xff) << 8 | ((c >> 2) & 0xff)
}

/// SDR colours converted into the HDR signal, remembered: the conversion
/// (a matrix and three square roots) is too slow for every pixel of a 4K
/// UI, and a UI has few colours.
struct ColourCache {
    /// Direct-mapped: key rgb + 1 (0: empty), value 10-bit components.
    keys: Vec<u32>,
    values: Vec<[u16; 3]>,
}

impl ColourCache {
    const SIZE: usize = 8192;

    fn new() -> Self {
        Self {
            keys: vec![0; Self::SIZE],
            values: vec![[0; 3]; Self::SIZE],
        }
    }

    /// A premultiplied UI pixel in the signal, premultiplied XRGB2101010.
    fn premultiplied10(&mut self, conv: &SdrInHdr, p: &PremultipliedRgbaColor) -> u32 {
        let a = p.alpha as u32;
        let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255);
        let rgb = un(p.red) << 16 | un(p.green) << 8 | un(p.blue);
        let i = ((rgb ^ (rgb >> 13)).wrapping_mul(0x9E37_79B1) >> 19) as usize % Self::SIZE;
        if self.keys[i] != rgb + 1 {
            self.keys[i] = rgb + 1;
            self.values[i] = conv.components((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
        }
        let pre = |c: u16| (c as u32 * a + 127) / 255;
        let [r, g, b] = self.values[i];
        matte_display::hdr::pack10(pre(r) as u16, pre(g) as u16, pre(b) as u16)
    }
}

/// `top` over `under`, both premultiplied ARGB8888.
fn over(top: u32, under: u32) -> u32 {
    let k = 255 - (top >> 24);
    if k == 0 {
        return top;
    }
    let ch = |shift: u32| {
        (((top >> shift) & 0xff) + (((under >> shift) & 0xff) * k + 127) / 255).min(255) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// The player's DMA-BUFs `remote` (its fds, one per plane) in this
/// process: each buffer taken once, planes sharing it sharing the fd.
fn take_fds(pidfd: &OwnedFd, remote: &[i32]) -> Result<Vec<std::sync::Arc<OwnedFd>>, String> {
    let mut taken: Vec<(i32, std::sync::Arc<OwnedFd>)> = Vec::new();
    let mut out = Vec::with_capacity(remote.len());
    for &r in remote {
        if let Some((_, f)) = taken.iter().find(|(t, _)| *t == r) {
            out.push(f.clone());
            continue;
        }
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_fd(), r, 0) };
        if fd < 0 {
            return Err(format!(
                "can't take the player's surface: {}",
                std::io::Error::last_os_error()
            ));
        }
        let f = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        taken.push((r, f.clone()));
        out.push(f);
    }
    Ok(out)
}

/// "P010", "NV12": a DRM format's name.
fn fourcc_name(f: u32) -> String {
    f.to_le_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        log::info!(
            "video: {} frames shown, {} dropped (late) since the last report; stopped",
            self.stats.0,
            self.stats.1
        );
        self.ring.release_shown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_blends_over_the_picture_only_where_it_paints() {
        let ring = Ring::create(4, 2, 2).unwrap();
        let path = ring.path().to_path_buf();
        let i = ring.acquire().unwrap();
        ring.frame_mut(i)
            .chunks_mut(4)
            .for_each(|p| p.copy_from_slice(&[0x40, 0x80, 0xC0, 0])); // B G R X
        ring.publish(i, 0, 0);
        let mut v = VideoLayer::open(&path, (4, 2), None, &mut None).unwrap();
        assert!(v.tick(Duration::ZERO));
        // Row 1, pixel 0: half-transparent white (premultiplied 128).
        v.overlay[4] = PremultipliedRgbaColor {
            red: 128,
            green: 128,
            blue: 128,
            alpha: 128,
        };
        v.ui_rendered(&[(0, 0, 4, 2)]);
        // A wider scanout buffer (pitch > width), like real ones.
        let mut dst = vec![0xDEAD_BEEFu32; 6 * 2];
        v.compose(&mut dst, 6);
        assert_eq!(dst[0], 0xC08040, "untouched picture");
        assert_eq!(
            dst[6],
            (128 + (0xC0 * 127 + 127) / 255) << 16
                | (128 + (0x80 * 127 + 127) / 255) << 8
                | (128 + (0x40 * 127 + 127) / 255)
        );
        assert_eq!(dst[7], 0xC08040);
        assert_eq!(dst[4], 0xDEAD_BEEF, "padding past the width is left alone");
    }

    #[test]
    fn ui_plane_pixels_are_premultiplied_argb() {
        let half_white = PremultipliedRgbaColor {
            red: 128,
            green: 128,
            blue: 128,
            alpha: 128,
        };
        assert_eq!(argb(&half_white), 0x8080_8080);
        assert_eq!(argb(&CLEAR), 0);
        // In PQ, SDR white is 203 nits: about 58% of the signal, premultiplied.
        let conv = SdrInHdr::new(Eotf::Pq);
        let mut cache = ColourCache::new();
        let white = PremultipliedRgbaColor {
            red: 255,
            green: 255,
            blue: 255,
            alpha: 255,
        };
        let w10 = cache.premultiplied10(&conv, &white);
        assert_eq!(
            w10,
            matte_display::hdr::pack10(
                conv.components(255, 255, 255)[0],
                conv.components(255, 255, 255)[1],
                conv.components(255, 255, 255)[2]
            )
        );
        let w = argb_from10(w10, 255);
        assert_eq!(w >> 24, 255);
        let r = (w >> 16) & 0xff;
        assert!((145..=150).contains(&r), "{r}");
        // Half white: half the signal's white, premultiplied; the cache
        // gives the same as converting again.
        let h10 = cache.premultiplied10(&conv, &half_white);
        assert_eq!(h10, cache.premultiplied10(&conv, &half_white));
        assert_eq!(argb_from10(h10, 128) >> 24, 128);
        assert!(((h10 >> 20) as i32 - (w10 >> 20) as i32 / 2).abs() <= 2);
    }

    /// `cargo test --release -p matte-shell -- --ignored compose_4k_hdr --nocapture`
    #[test]
    #[ignore]
    fn compose_4k_hdr_with_a_panel() {
        let (w, h) = (3840u32, 2160u32);
        let ring = Ring::create(w, h, 2).unwrap();
        let path = ring.path().to_path_buf();
        let i = ring.acquire().unwrap();
        ring.frame_mut(i).fill(0x40);
        ring.publish(i, 0, 0);
        let mut v = VideoLayer::open(&path, (w, h), Some(Eotf::Pq), &mut None).unwrap();
        v.tick(Duration::ZERO);
        // A panel over the right third: varied colours, partly transparent.
        for y in 0..h as usize {
            for x in (w as usize * 2 / 3)..w as usize {
                let a = if x % 7 == 0 { 200 } else { 255 };
                let c = ((x * 3 + y) % 256) as u8;
                v.overlay[y * w as usize + x] = PremultipliedRgbaColor {
                    red: (c as u32 * a / 255) as u8,
                    green: (c as u32 * a / 255) as u8,
                    blue: 40,
                    alpha: a as u8,
                };
            }
        }
        let t = Instant::now();
        v.ui_rendered(&[(0, 0, w, h)]);
        let convert = t.elapsed();
        let mut dst = vec![0u32; (w * h) as usize];
        let t = Instant::now();
        for _ in 0..10 {
            v.compose(&mut dst, w as usize);
        }
        let per_frame = t.elapsed() / 10;
        // The way it was: every UI pixel converted on every frame.
        let conv = SdrInHdr::new(Eotf::Pq);
        let t = Instant::now();
        let mut acc = 0u32;
        for p in &v.overlay {
            acc ^= conv.blend((p.red, p.green, p.blue, p.alpha), 0x1004_0100);
        }
        let old = t.elapsed();
        println!("UI converted once: {convert:?}; compose per frame: {per_frame:?}; old per-frame blend alone: {old:?} ({acc})");
    }

    #[test]
    fn hdr_ui_blends_as_converted_once() {
        // HDR: the UI's colour, converted when it was drawn, over the frame.
        let ring = Ring::create(2, 1, 2).unwrap();
        let path = ring.path().to_path_buf();
        let i = ring.acquire().unwrap();
        ring.frame_mut(i).fill(0);
        ring.publish(i, 0, 0);
        let mut v = VideoLayer::open(&path, (2, 1), Some(Eotf::Pq), &mut None).unwrap();
        assert!(v.tick(Duration::ZERO));
        v.overlay[0] = PremultipliedRgbaColor {
            red: 255,
            green: 255,
            blue: 255,
            alpha: 255,
        };
        v.overlay[1] = PremultipliedRgbaColor {
            red: 128,
            green: 128,
            blue: 128,
            alpha: 128,
        };
        v.ui_rendered(&[(0, 0, 2, 1)]);
        let mut dst = vec![0u32; 2];
        v.compose(&mut dst, 2);
        let conv = SdrInHdr::new(Eotf::Pq);
        assert_eq!(dst[0], conv.blend((255, 255, 255, 255), 0));
        // Over black, a premultiplied half white is the converted colour
        // scaled by its alpha (the old per-frame blend rounds the same way).
        let old = conv.blend((128, 128, 128, 128), 0);
        assert!(
            ((dst[1] >> 20) as i32 - (old >> 20) as i32).abs() <= 1,
            "{:x} vs {:x}",
            dst[1],
            old
        );
    }

    #[test]
    fn the_ui_goes_over_the_subtitles() {
        let opaque_red = 0xFFFF_0000;
        assert_eq!(over(opaque_red, 0xFF00_FF00), opaque_red);
        assert_eq!(
            over(0, 0x8040_4040),
            0x8040_4040,
            "clear UI shows the subtitle"
        );
        // Half-transparent white over opaque black text outline.
        assert_eq!(over(0x8080_8080, 0xFF00_0000), 0xFF80_8080);
    }

    #[test]
    fn a_plane_ring_composes_black_under_the_ui() {
        let ring = Ring::create_planes(4, 2, 2).unwrap();
        let path = ring.path().to_path_buf();
        let i = ring.acquire().unwrap();
        ring.publish_plane(
            i,
            &matte_media::video::PlaneFrame {
                surface: 0,
                src: [0, 0, 4, 2],
                dst: (0, 0, 4, 2),
                encoding: Encoding::Bt709,
                full_range: false,
                subtitles: None,
                hdr: None,
            },
            0,
            0,
        );
        let mut v = VideoLayer::open(&path, (4, 2), None, &mut None).unwrap();
        assert!(v.planes() && !v.on_plane());
        assert!(v.tick(Duration::ZERO));
        let mut dst = vec![0xDEAD_BEEFu32; 4 * 2];
        v.compose(&mut dst, 4);
        assert!(dst.iter().all(|&p| p == 0));
    }
}
