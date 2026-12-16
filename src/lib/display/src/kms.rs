//! Display ownership through KMS.
//!
//! The shell opens the DRM device, picks the connected connector, decides the
//! mode with [`crate::modes::choose_auto_ui_mode`] and presents frames in one of
//! two ways, see [`Present`]. HDR metadata (HDR_OUTPUT_METADATA, Colorspace,
//! max bpc) is set through the same device. Video decoded on the GPU can go
//! on its own plane, the UI on one above it (`planes`, decision 0017);
//! otherwise the UI path only needs the primary plane.

use crate::edid::{self, Edid};
use crate::hdr::{self, Eotf, Mastering, SdrInHdr};
use crate::modes::{self, Mode};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, ClipRect, Device as ControlDevice,
    PageFlipFlags,
};
use drm::Device;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use std::time::{Duration, Instant};
use matte_policy::DisplayPolicy;

mod planes;
pub use planes::{Dmabuf, Placement, VideoFb};

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Device for Card {}
impl ControlDevice for Card {}

fn exact_refresh(m: &drm::control::Mode) -> f64 {
    let (_, _, htotal) = m.hsync();
    let (_, _, vtotal) = m.vsync();
    if htotal == 0 || vtotal == 0 {
        return m.vrefresh() as f64;
    }
    let hz = m.clock() as f64 * 1000.0 / (htotal as f64 * vtotal as f64);
    (hz * 1000.0).round() / 1000.0
}

fn preferred_panel(modes: &[drm::control::Mode]) -> Option<(u32, u32)> {
    modes
        .iter()
        .find(|m| {
            usable(m)
                && m.mode_type()
                    .contains(drm::control::ModeTypeFlags::PREFERRED)
        })
        .map(|m| to_mode(m).size())
}

/// Modes the box can use: progressive only. Interlaced and double-scan
/// modes (1080i) would show up as duplicates of progressive rates.
fn usable(m: &drm::control::Mode) -> bool {
    use drm::control::ModeFlags;
    !m.flags()
        .intersects(ModeFlags::INTERLACE | ModeFlags::DBLSCAN)
}

fn to_mode(m: &drm::control::Mode) -> Mode {
    let (w, h) = m.size();
    Mode::new(w as u32, h as u32, exact_refresh(m))
}

/// How finished frames reach the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    /// Two buffers, page flip on vblank. Real scanout hardware: a flip only
    /// swaps a pointer, never tears, and costs nothing.
    Flip,
    /// One buffer, then DIRTYFB with the changed rectangles. For virtual GPUs,
    /// where "scanout" is a copy to the host: virtio-gpu drops damage
    /// information whenever the framebuffer changes, so flipping would upload
    /// the whole frame (33 MB at 4K) every time. The copy happens inside the
    /// commit, so the host never sees a half-drawn frame.
    Damage,
}

/// Drivers whose scanout is a copy (see [`Present::Damage`]). Everything
/// else flips.
const COPYING_DRIVERS: &[&str] = &["virtio_gpu"];

/// What the shell shows in Settings about the display.
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub connector: String,
    pub mode: Mode,
    pub edid: Option<Edid>,
    pub offered: Vec<Mode>,
    /// The TV's native resolution (the mode its EDID marks preferred).
    pub native: Option<(u32, u32)>,
    /// The driver can drive this output with variable refresh rate
    /// (connector property `vrr_capable`). virtio-gpu never can.
    pub vrr_capable: bool,
    /// The GPU's kernel driver ("i915", "amdgpu", "virtio_gpu").
    pub driver: String,
    /// The render node that draws and decodes for this card (decision
    /// 0044), if there is one.
    pub render_node: Option<std::path::PathBuf>,
    /// The connector's `max bpc` property: its value and the most the
    /// driver allows. `None` without the property (no deep colour).
    pub max_bpc: Option<(u64, u64)>,
    /// The driver can send HDR metadata to the TV (`HDR_OUTPUT_METADATA`).
    pub hdr_metadata: bool,
    /// Video can go on a display plane under a UI plane (atomic API, a
    /// plane that takes YCbCr, one taking ARGB8888 above it).
    pub video_planes: bool,
}

/// How the UI plane is set in a plane commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiPlane {
    /// Nothing of the UI shows: the plane is off.
    Off,
    /// As last time.
    Same,
    /// What was just drawn into [`KmsDisplay::ui_plane_buffer`].
    New,
    /// A buffer the GPU drew the UI plane into (premultiplied ARGB8888),
    /// shown as it is. The one it replaces goes to
    /// [`KmsDisplay::take_released`]; if the commit fails, the caller keeps it.
    Gpu(GpuBuffer),
}

/// The UI plane's two ARGB8888 buffers while video is on a plane.
type UiBuffers = ([DumbBuffer; 2], [framebuffer::Handle; 2], [Mapping; 2]);

/// A scanout buffer mapped into our memory for as long as it exists:
/// mapping it for every frame would fault every page in again.
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

impl Mapping {
    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut u32, self.len / 4) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

pub struct KmsDisplay {
    card: Card,
    crtc: crtc::Handle,
    connector: connector::Handle,
    buffers: [DumbBuffer; 2],
    maps: [Mapping; 2],
    fbs: [framebuffer::Handle; 2],
    /// When the last page flip reached the screen (vblank pacing): the
    /// kernel's timestamp of the flip, not when we read its event.
    last_flip: Option<std::time::Instant>,
    /// A flip whose event didn't come in time (see `wait_flip`): read
    /// before anything else is committed.
    flip_pending: bool,
    back: usize,
    present: Present,
    /// Rectangles copied into the scanout buffers last frame: with two
    /// flipped buffers, the back buffer is two frames old and needs them too.
    prev_damage: Vec<(i32, i32, u32, u32)>,
    drm_modes: Vec<drm::control::Mode>,
    current: drm::control::Mode,
    /// Mode the UI returns to after playback (the user's refresh rate, or Auto).
    pub ui_mode: Mode,
    /// What the policy chose on its own at boot ("Auto").
    pub auto_mode: Mode,
    pub info: DisplayInfo,
    vrr_on: bool,
    /// The HDR signal the TV gets, if any (see [`Self::set_hdr`]): the
    /// buffers are then 10-bit BT.2020 and the UI is converted into them.
    hdr: Option<SdrInHdr>,
    /// `max bpc` and the `HDR_OUTPUT_METADATA` blob while in HDR.
    sdr_bpc: Option<u64>,
    hdr_blob: Option<u64>,
    /// Video and UI planes, if the driver has them (see `planes`).
    planes: Option<planes::Planes>,
    /// The primary plane through atomic commits, for GPU buffers shown
    /// with their fence (`present_gpu`), if the driver can.
    primary: Option<planes::Primary>,
    /// The video plane shows video now (not the UI buffers).
    in_planes: bool,
    ui_bufs: Option<UiBuffers>,
    /// The UI buffer on screen; the other is drawn into.
    ui_front: usize,
    /// UI shown in the last plane commit, and the GPU's buffer it is
    /// (else one of `ui_bufs`).
    ui_on: bool,
    ui_gpu_front: Option<u64>,
    /// Video framebuffers let go of: destroyed after the next flip (taking
    /// one away while the screen shows it would turn its plane off).
    retired: Vec<VideoFb>,
    /// Buffers the GPU drew the UI into, made framebuffers once (by their
    /// key), the one on screen, and those the screen left since the caller
    /// last took them back ([`Self::take_released`]).
    gpu_fbs: Vec<(u64, framebuffer::Handle)>,
    gpu_front: Option<u64>,
    released: Vec<u64>,
    /// The dumb buffers missed what the GPU drew: the next CPU frame is
    /// copied whole, and shown with a flip even in damage mode.
    dumb_stale: bool,
}

/// A buffer the GPU drew the UI into, as the display takes it: its planes'
/// GEM handles on the display's own card fd (a GBM device made on
/// [`KmsDisplay::card_fd`]), pitches and offsets, format and modifier.
/// `key` names it among the buffers the caller reuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuBuffer {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub handles: [u32; 4],
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
}

/// How long one wait for a page flip event lasts, and how many are made
/// before the flip is given up on (a 24 Hz refresh is 42 ms).
const FLIP_WAIT: Duration = Duration::from_millis(100);
const FLIP_TRIES: u32 = 3;

/// CLOCK_MONOTONIC now, the clock of DRM event timestamps.
fn monotonic_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// The `Instant` of a flip from its event's timestamp (`stamp`, on
/// CLOCK_MONOTONIC like `Instant` on Linux): `now` minus how long ago it
/// was. A timestamp that doesn't make sense (none, in the future, more than
/// a second old: a driver on another clock) gives `now`, when it was read.
fn flip_instant(stamp: Duration, mono_now: Duration, now: Instant) -> Instant {
    match mono_now.checked_sub(stamp) {
        Some(age) if !stamp.is_zero() && age < Duration::from_secs(1) => {
            now.checked_sub(age).unwrap_or(now)
        }
        _ => now,
    }
}

/// Scanout buffers, their framebuffers and their mappings.
type Buffers = ([DumbBuffer; 2], [framebuffer::Handle; 2], [Mapping; 2]);

impl KmsDisplay {
    /// Open `/dev/dri/cardN` and take over its first connected output, at
    /// the user's preferred refresh rate if the TV offers it.
    pub fn open(
        path: &Path,
        policy: &DisplayPolicy,
        preferred_size: Option<(u32, u32)>,
        preferred_hz: Option<f64>,
    ) -> io::Result<Self> {
        let card = Card(OpenOptions::new().read(true).write(true).open(path)?);
        let gpu = crate::gpu::Gpu::for_card(path);
        let driver = card
            .get_driver()
            .map(|d| d.name().to_string_lossy().into_owned())
            .unwrap_or_default();
        let present = if COPYING_DRIVERS.contains(&driver.as_str()) {
            Present::Damage
        } else {
            Present::Flip
        };
        let res = card.resource_handles()?;

        // Connected outputs the policy allows, most preferred first; the
        // first one offering a UI mode the policy accepts wins.
        let mut candidates: Vec<(usize, connector::Info)> = res
            .connectors()
            .iter()
            .filter_map(|&h| card.get_connector(h, true).ok())
            .filter(|c| c.state() == connector::State::Connected)
            .filter_map(|c| policy.output_rank(c.interface().as_str()).map(|r| (r, c)))
            .collect();
        candidates.sort_by_key(|(rank, c)| (*rank, c.interface_id()));
        let candidates: Vec<connector::Info> = candidates.into_iter().map(|(_, c)| c).collect();
        let conn = candidates
            .iter()
            .find(|c| {
                let offered: Vec<Mode> = c.modes().iter().filter(|m| usable(m)).map(to_mode).collect();
                let ok = modes::choose_auto_ui_mode(policy, &offered, None, preferred_panel(c.modes())).is_some();
                if !ok {
                    log::warn!(
                        "display: {}-{} skipped: none of its {} modes matches the UI policy",
                        c.interface().as_str(),
                        c.interface_id(),
                        offered.len()
                    );
                }
                ok
            })
            // None offers one (a laptop's panel alone): the most preferred
            // one, at its own mode (modes::auto_or_native).
            .or_else(|| candidates.iter().find(|c| c.modes().iter().any(usable)))
            .cloned()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no connected output that display-modes.toml allows")
            })?;
        let conn_name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());

        let edid = read_edid(&card, conn.handle());
        let vrr_capable = prop_value(&card, conn.handle(), "vrr_capable").is_some_and(|v| v != 0);
        let max_bpc = prop_value(&card, conn.handle(), "max bpc").map(|v| {
            (
                v,
                prop_range_max(&card, conn.handle(), "max bpc").unwrap_or(v),
            )
        });
        let hdr_metadata = prop_value(&card, conn.handle(), "HDR_OUTPUT_METADATA").is_some();
        let usable_modes: Vec<drm::control::Mode> =
            conn.modes().iter().filter(|m| usable(m)).copied().collect();
        let offered: Vec<Mode> = usable_modes.iter().map(to_mode).collect();
        let native = preferred_panel(&usable_modes);

        // The CRTC currently driving this connector (firmware/boot state).
        let current_crtc = conn
            .current_encoder()
            .and_then(|e| card.get_encoder(e).ok())
            .and_then(|e| e.crtc());
        let current_mode = current_crtc
            .and_then(|c| card.get_crtc(c).ok())
            .and_then(|c| c.mode());

        let firmware = current_mode.as_ref().map(to_mode);
        let auto = match modes::choose_auto_ui_mode(policy, &offered, firmware, native) {
            Some(m) => m,
            None => {
                let m = modes::native_mode(&offered)
                    .ok_or_else(|| io::Error::other("display offers no usable mode"))?;
                log::warn!(
                    "display: {}-{} offers no mode in display-modes.toml `ui`; using its own, {}",
                    conn.interface().as_str(),
                    conn.interface_id(),
                    m.label()
                );
                m
            }
        };
        let wanted =
            modes::apply_preferences(&offered, auto, preferred_size, preferred_hz).unwrap_or(auto);
        if let Some((w, h)) = preferred_size.filter(|&s| s != wanted.size()) {
            log::warn!(
                "display: preferred {w}x{h} isn't offered; using {}",
                wanted.size_label()
            );
        }
        if let Some(hz) = preferred_hz
            .filter(|&hz| (wanted.refresh - hz).abs() >= matte_policy::UI_REFRESH_TOLERANCE_HZ)
        {
            log::warn!(
                "display: preferred {hz} Hz isn't offered at {}; using {}",
                wanted.size_label(),
                wanted.rate_label()
            );
        }
        let drm_mode = current_mode
            .filter(|m| to_mode(m) == wanted)
            .or_else(|| usable_modes.iter().find(|m| to_mode(m) == wanted).copied())
            .expect("chosen mode comes from the offered list");

        let crtc = match current_crtc {
            Some(c) => c,
            None => {
                // Pick a CRTC one of the connector's encoders can drive.
                let enc = conn
                    .encoders()
                    .iter()
                    .filter_map(|&e| card.get_encoder(e).ok())
                    .next()
                    .ok_or_else(|| io::Error::other("connector has no encoder"))?;
                *res.filter_crtcs(enc.possible_crtcs())
                    .first()
                    .ok_or_else(|| io::Error::other("no usable CRTC"))?
            }
        };

        let (w, h) = drm_mode.size();
        let (b0, f0, m0) = scanout_buffer(&card, (w as u32, h as u32), false)?;
        let (b1, f1, m1) = scanout_buffer(&card, (w as u32, h as u32), false)?;
        card.set_crtc(crtc, Some(f0), (0, 0), &[conn.handle()], Some(drm_mode))?;
        // Video planes only where scanout is real (not a copy to a host).
        let planes = if present == Present::Flip {
            planes::find(&card, crtc)
        } else {
            None
        };
        let primary = if present == Present::Flip {
            planes::primary(&card, crtc)
        } else {
            None
        };

        let mode = to_mode(&drm_mode);
        log::info!(
            "display: {conn_name} {} ({}), {} modes offered{}, driver {driver}, render node {}, present {present:?}",
            mode.label(),
            if current_mode.map(|m| to_mode(&m)) == Some(mode) { "kept firmware mode" } else { "mode set" },
            offered.len(),
            edid.as_ref().and_then(|e| e.name.as_ref()).map(|n| format!(", TV: {n}")).unwrap_or_default(),
            gpu.render_node
                .as_ref()
                .map(|r| format!("{} ({})", r.display(), gpu.render_driver))
                .unwrap_or_else(|| "none".into())
        );

        Ok(Self {
            card,
            crtc,
            connector: conn.handle(),
            buffers: [b0, b1],
            maps: [m0, m1],
            fbs: [f0, f1],
            last_flip: None,
            flip_pending: false,
            // Damage mode draws into the buffer on screen.
            back: if present == Present::Flip { 1 } else { 0 },
            present,
            prev_damage: Vec::new(),
            drm_modes: usable_modes,
            current: drm_mode,
            ui_mode: mode,
            auto_mode: auto,
            info: DisplayInfo {
                connector: conn_name,
                mode,
                edid,
                offered,
                native,
                vrr_capable,
                driver,
                render_node: gpu.render_node,
                max_bpc,
                hdr_metadata,
                video_planes: planes.is_some(),
            },
            vrr_on: false,
            hdr: None,
            sdr_bpc: None,
            hdr_blob: None,
            planes,
            primary,
            in_planes: false,
            ui_bufs: None,
            ui_front: 0,
            ui_on: false,
            ui_gpu_front: None,
            retired: Vec::new(),
            gpu_fbs: Vec::new(),
            gpu_front: None,
            released: Vec::new(),
            dumb_stale: false,
        })
    }

    pub fn present_mode(&self) -> Present {
        self.present
    }

    pub fn size(&self) -> (u32, u32) {
        (self.info.mode.width, self.info.mode.height)
    }

    /// Pixels per row of the back buffer (pitch / 4).
    pub fn stride(&self) -> usize {
        use drm::buffer::Buffer;
        self.buffers[self.back].pitch() as usize / 4
    }

    /// The HDR signal the TV gets (None: SDR). While it is on, the buffers
    /// are XRGB2101010 in that signal; [`Self::sdr_in_hdr`] converts SDR
    /// pixels for them.
    pub fn hdr(&self) -> Option<Eotf> {
        self.hdr.as_ref().map(|h| h.eotf)
    }

    pub fn sdr_in_hdr(&self) -> Option<&SdrInHdr> {
        self.hdr.as_ref()
    }

    /// Draw into the back buffer (XRGB8888, little endian; XRGB2101010
    /// while in HDR).
    pub fn draw<R>(&mut self, f: impl FnOnce(&mut [u32], usize) -> R) -> R {
        let stride = self.stride();
        f(self.maps[self.back].pixels(), stride)
    }

    /// Draw a whole frame straight into the back buffer with `f` (pixels,
    /// stride), then show it. For callers that write each pixel once and
    /// never read it back (video): write-combined memory is fast for that.
    pub fn present_frame(&mut self, f: impl FnOnce(&mut [u32], usize)) -> io::Result<()> {
        let (w, h) = self.size();
        self.draw(f);
        let full = [(0, 0, w, h)];
        self.prev_damage = full.to_vec();
        self.present(&full)
    }

    /// When the next refresh starts, from the last page flip: a frame
    /// picked now is shown then. None until a flip happened (or without
    /// page flips).
    pub fn next_vblank(&self) -> Option<std::time::Instant> {
        let last = self.last_flip?;
        let period = std::time::Duration::from_secs_f64(1.0 / self.info.mode.refresh.max(1.0));
        let now = std::time::Instant::now();
        let mut t = last + period;
        // Too close to make it: the one after.
        while t < now + std::time::Duration::from_millis(1) {
            t += period;
        }
        Some(t)
    }

    /// Present a frame rendered in ordinary memory (`shadow`, `stride`
    /// pixels per row): copy the rectangles that changed into the scanout
    /// buffer, then show it.
    ///
    /// Why not render straight into the scanout buffer: GPU drivers map
    /// dumb buffers write-combined (i915, amdgpu), so writes are fast but
    /// every read goes uncached to memory, and a software renderer reads
    /// constantly (blending text, shadows, fades). Measured on an i7-11850H
    /// with i915: 66-150 ms per 1080p frame rendering in place. Copying the
    /// damaged rows out of cached memory is a sequential write, which
    /// write-combining is made for.
    pub fn present_shadow(
        &mut self,
        shadow: &[u32],
        stride: usize,
        damage: &[(i32, i32, u32, u32)],
    ) -> io::Result<()> {
        let (w, h) = self.size();
        // A full-screen change covers whatever the older buffer lacks.
        let full = damage.iter().any(|&(x, y, dw, dh)| {
            x <= 0 && y <= 0 && x + dw as i32 >= w as i32 && y + dh as i32 >= h as i32
        });
        // After GPU frames, the buffer is all stale.
        let whole = [(0, 0, w, h)];
        let damage = if self.dumb_stale { &whole[..] } else { damage };
        let older = if self.present == Present::Flip && !full && !self.dumb_stale {
            self.prev_damage.as_slice()
        } else {
            &[]
        };
        let rects = copy_rects(damage, older, w, h);
        let stride_dst = self.stride();
        let hdr = self.hdr.take();
        let px = self.maps[self.back].pixels();
        match &hdr {
            // The UI is SDR: converted into the HDR signal.
            Some(conv) => {
                for &(x1, y1, x2, y2) in &rects {
                    for row in y1..y2 {
                        conv.convert_row(
                            &shadow[row * stride + x1..row * stride + x2],
                            &mut px[row * stride_dst + x1..row * stride_dst + x2],
                        );
                    }
                }
            }
            None => copy_into(px, stride_dst, shadow, stride, &rects),
        }
        self.hdr = hdr;
        self.prev_damage = damage.to_vec();
        self.present(damage)
    }

    /// Show what was drawn and wait until it is on screen. `damage` lists
    /// the rectangles that changed (x, y, w, h); only [`Present::Damage`]
    /// uses it.
    pub fn present(&mut self, damage: &[(i32, i32, u32, u32)]) -> io::Result<()> {
        // From a GPU frame back to our buffers: a flip, whatever the mode.
        let back_from_gpu = self.gpu_front.is_some();
        if self.present == Present::Damage && !back_from_gpu {
            let (w, h) = self.size();
            let clips: Vec<ClipRect> = damage
                .iter()
                .filter_map(|&(x, y, dw, dh)| {
                    let x1 = x.clamp(0, w as i32) as u16;
                    let y1 = y.clamp(0, h as i32) as u16;
                    let x2 = (x + dw as i32).clamp(0, w as i32) as u16;
                    let y2 = (y + dh as i32).clamp(0, h as i32) as u16;
                    (x2 > x1 && y2 > y1).then(|| ClipRect::new(x1, y1, x2, y2))
                })
                .collect();
            if clips.is_empty() {
                return Ok(());
            }
            // A blocking commit: returns once the frame is on screen.
            return self.card.dirty_framebuffer(self.fbs[self.back], &clips);
        }
        let fb = self.fbs[self.back];
        if !self.flip_to(fb)? {
            return Ok(());
        }
        self.gpu_off_screen();
        self.dumb_stale = false;
        if self.present == Present::Flip {
            self.back ^= 1;
        }
        Ok(())
    }

    /// Flip to `fb` and wait for it (vblank-paced). False if the frame was
    /// skipped: the flip before it still hasn't happened.
    fn flip_to(&mut self, fb: framebuffer::Handle) -> io::Result<bool> {
        self.settle_flip();
        match self
            .card
            .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
        {
            Ok(()) => self.wait_flip()?,
            // The late flip still hasn't happened: skip this frame rather
            // than wait (the UI keeps running; the next frame tries again).
            Err(e) if self.flip_pending && e.raw_os_error() == Some(libc::EBUSY) => {
                return Ok(false)
            }
            // Drivers without page flip support: fall back to a mode set.
            Err(_) => {
                let mode = self.card.get_crtc(self.crtc)?.mode();
                self.card
                    .set_crtc(self.crtc, Some(fb), (0, 0), &[self.connector], mode)?;
            }
        }
        Ok(true)
    }

    /// The GPU's buffer left the screen (our own buffers, or video, took
    /// its place): it goes back to the caller, our buffers are stale.
    fn gpu_off_screen(&mut self) {
        if let Some(k) = self.gpu_front.take() {
            self.released.push(k);
            self.dumb_stale = true;
            self.prev_damage.clear();
        }
    }

    /// The display's card, for a GBM device whose buffers it can show as
    /// they are ([`Self::present_gpu`]).
    pub fn card_fd(&self) -> BorrowedFd<'_> {
        self.card.as_fd()
    }

    /// The modifiers the primary plane takes `fourcc` in (its IN_FORMATS),
    /// for buffers the GPU draws to be scanned out. Empty if the driver
    /// doesn't say (then the GPU's own layout).
    pub fn primary_modifiers(&self, fourcc: u32) -> Vec<u64> {
        use drm::ClientCapability;
        let _ = self
            .card
            .set_client_capability(ClientCapability::UniversalPlanes, true);
        let Ok(res) = self.card.resource_handles() else {
            return Vec::new();
        };
        let Ok(handles) = self.card.plane_handles() else {
            return Vec::new();
        };
        for h in handles {
            let Ok(info) = self.card.get_plane(h) else {
                continue;
            };
            if !res.filter_crtcs(info.possible_crtcs()).contains(&self.crtc) {
                continue;
            }
            let primary = prop_value(&self.card, h, "type")
                .is_some_and(|v| Some(v) == enum_value(&self.card, h, "type", "Primary"));
            if primary {
                return self.plane_modifiers(h, fourcc);
            }
        }
        Vec::new()
    }

    /// The same for the UI plane above video (decision 0017), if there is
    /// one: for buffers the GPU draws the UI into for it.
    pub fn ui_plane_modifiers(&self, fourcc: u32) -> Vec<u64> {
        match &self.planes {
            Some(p) => self.plane_modifiers(p.ui, fourcc),
            None => Vec::new(),
        }
    }

    fn plane_modifiers(&self, h: drm::control::plane::Handle, fourcc: u32) -> Vec<u64> {
        let Some(blob) = prop_value(&self.card, h, "IN_FORMATS").filter(|&b| b != 0) else {
            return Vec::new();
        };
        self.card
            .get_property_blob(blob)
            .map(|b| in_formats_modifiers(&b, fourcc))
            .unwrap_or_default()
    }

    /// Show a buffer the GPU drew the UI into (the whole frame) and wait
    /// until it is on screen. The one it replaces goes to
    /// [`Self::take_released`]. In damage mode (virtio-gpu) this is a flip
    /// too: the GPU's buffer lives on the host, there is nothing to copy.
    ///
    /// `fence`: signals when the GPU is done drawing it (explicit sync,
    /// decision 0044). The display waits for it itself where the driver
    /// takes fences on the primary plane (an atomic commit); else the CPU
    /// waits for it before the flip. Without one, the kernel's implicit
    /// fences on the buffer do.
    pub fn present_gpu(&mut self, b: &GpuBuffer, fence: Option<BorrowedFd<'_>>) -> io::Result<()> {
        let fb = self.gpu_fb(b, false)?;
        let atomic = match (fence, &self.primary) {
            (Some(f), Some(p)) if !self.in_planes => Some(p.flip(fb, f)),
            _ => None,
        };
        let flipped = match atomic {
            Some(req) => match self.atomic_flip(req) {
                Ok(()) => Ok(true),
                Err(e) => {
                    // A driver that refuses it: the CPU waits, then the
                    // plain flip, from now on.
                    log::warn!("display: an atomic flip with a fence failed ({e}); the CPU waits for fences");
                    self.primary = None;
                    wait_fence(fence.expect("atomic only with a fence"));
                    self.flip_to(fb)
                }
            },
            None => {
                if let Some(f) = fence {
                    wait_fence(f);
                }
                self.flip_to(fb)
            }
        }
        .map_err(|e| io::Error::new(e.kind(), format!("page flip: {e}")))?;
        if !flipped {
            // Not shown: the caller takes it back now.
            self.released.push(b.key);
            return Ok(());
        }
        if let Some(old) = self.gpu_front.replace(b.key) {
            self.released.push(old);
        }
        self.dumb_stale = true;
        self.prev_damage.clear();
        Ok(())
    }

    /// The framebuffer of a buffer the GPU drew, made the first time
    /// (`alpha`: kept, for the UI plane; else shown as opaque).
    fn gpu_fb(&mut self, b: &GpuBuffer, alpha: bool) -> io::Result<framebuffer::Handle> {
        if let Some((_, fb)) = self.gpu_fbs.iter().find(|(k, _)| *k == b.key) {
            return Ok(*fb);
        }
        let modifiers = self
            .card
            .get_driver_capability(drm::DriverCapability::AddFB2Modifiers)
            .is_ok_and(|v| v != 0);
        let fb = gpu_framebuffer(&self.card, b, modifiers, alpha).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "framebuffer of {}x{} {} modifier {:#x}: {e}",
                    b.width,
                    b.height,
                    fourcc_name(b.fourcc),
                    b.modifier
                ),
            )
        })?;
        self.gpu_fbs.push((b.key, fb));
        Ok(fb)
    }

    /// The caller let go of these GPU buffers: their framebuffers go (none
    /// of them is on screen).
    pub fn forget_gpu_keys(&mut self, keys: &[u64]) {
        let on = [self.gpu_front, self.ui_gpu_front];
        self.gpu_fbs.retain(|(k, fb)| {
            if !keys.contains(k) || on.contains(&Some(*k)) {
                return true;
            }
            let _ = self.card.destroy_framebuffer(*fb);
            false
        });
    }

    /// GPU buffers no longer on screen since the last call: the caller may
    /// draw into them again.
    pub fn take_released(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.released)
    }

    /// The caller let go of its GPU buffers (a new size): their
    /// framebuffers go, but for the one on screen, if any.
    pub fn forget_gpu_buffers(&mut self) {
        let on = [self.gpu_front, self.ui_gpu_front];
        self.gpu_fbs.retain(|(k, fb)| {
            if on.contains(&Some(*k)) {
                return true;
            }
            let _ = self.card.destroy_framebuffer(*fb);
            false
        });
        self.released.clear();
    }

    /// The framebuffer on screen now.
    fn front_fb(&self) -> framebuffer::Handle {
        self.gpu_front
            .and_then(|k| self.gpu_fbs.iter().find(|(g, _)| *g == k))
            .map_or(self.fbs[self.front()], |(_, fb)| *fb)
    }

    /// Wait for the flip event (vblank-paced), but not forever: a driver or
    /// TV that never completes a flip must not freeze the UI. After
    /// `FLIP_TRIES` waits of `FLIP_WAIT` the flip is taken as done and its
    /// event read later (`settle_flip`).
    fn wait_flip(&mut self) -> io::Result<()> {
        for _ in 0..FLIP_TRIES {
            if self.read_flip(FLIP_WAIT)? {
                return Ok(());
            }
        }
        log::warn!(
            "display: no page flip event after {:?}; going on without it",
            FLIP_WAIT * FLIP_TRIES
        );
        self.flip_pending = true;
        self.last_flip = None;
        Ok(())
    }

    /// Before the next commit: read the event of a flip that was late, so
    /// the commit isn't refused as busy (and that event isn't taken for the
    /// next flip's).
    fn settle_flip(&mut self) {
        if self.flip_pending && !self.read_flip(FLIP_WAIT).unwrap_or(false) {
            log::debug!("display: the late page flip is still pending");
        }
    }

    /// Wait up to `timeout` for a page flip event. Did it come?
    fn read_flip(&mut self, timeout: Duration) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: self.card.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let r =
                unsafe { libc::poll(&mut pfd, 1, left.as_millis().min(i32::MAX as u128) as i32) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if r > 0 {
                for ev in self.card.receive_events()? {
                    if let drm::control::Event::PageFlip(f) = ev {
                        self.last_flip =
                            Some(flip_instant(f.duration, monotonic_now(), Instant::now()));
                        self.flip_pending = false;
                        return Ok(true);
                    }
                }
            }
            if left.is_zero() || r == 0 {
                return Ok(false);
            }
        }
    }

    fn front(&self) -> usize {
        match self.present {
            Present::Flip => self.back ^ 1,
            Present::Damage => self.back,
        }
    }

    /// Blank the screen (standby). The TV sees "no signal".
    pub fn blank(&mut self) -> io::Result<()> {
        self.leave_planes()?;
        self.card.set_crtc(self.crtc, None, (0, 0), &[], None)
    }

    /// Light the screen again with the last presented frame.
    pub fn unblank(&mut self) -> io::Result<()> {
        let front = self.front_fb();
        self.card.set_crtc(
            self.crtc,
            Some(front),
            (0, 0),
            &[self.connector],
            Some(self.current),
        )
    }

    /// Turn variable refresh rate on or off (CRTC property `VRR_ENABLED`).
    /// While on, the TV refreshes when a frame is flipped, within its VRR
    /// range, so presenting at the content's cadence sets the refresh rate.
    pub fn set_vrr(&mut self, on: bool) -> io::Result<()> {
        if on == self.vrr_on {
            return Ok(());
        }
        if on && !self.info.vrr_capable {
            return Err(io::Error::other(
                "this output can't do variable refresh rate",
            ));
        }
        let prop = find_prop(&self.card, self.crtc, "VRR_ENABLED")
            .ok_or_else(|| io::Error::other("the driver has no VRR_ENABLED property"))?;
        self.card.set_property(self.crtc, prop, on as u64)?;
        self.vrr_on = on;
        log::info!(
            "display: variable refresh rate {}",
            if on { "on" } else { "off" }
        );
        Ok(())
    }

    /// Make `mode` the UI mode (the user picked a resolution or refresh
    /// rate) and switch to it now.
    pub fn set_ui_mode(&mut self, mode: Mode) -> io::Result<()> {
        if mode != self.info.mode {
            self.set_mode(mode)?;
        }
        self.ui_mode = mode;
        Ok(())
    }

    /// Switch mode. At the same resolution only the timing changes (playback
    /// mode matching); a new resolution gets new scanout buffers, starting
    /// black, and [`Self::size`] changes: the caller redraws everything.
    pub fn set_mode(&mut self, mode: Mode) -> io::Result<()> {
        self.leave_planes()?;
        let m = *self
            .drm_modes
            .iter()
            .find(|m| to_mode(m) == mode)
            .ok_or_else(|| io::Error::other("mode not offered by the display"))?;
        if mode.size() != self.info.mode.size() {
            let bufs = self.new_buffers(mode.size(), self.hdr.is_some())?;
            self.install_buffers(bufs, m)?;
            self.info.mode = mode;
            log::info!("display: now {}", mode.label());
            return Ok(());
        }
        let front = self.front_fb();
        self.card
            .set_crtc(self.crtc, Some(front), (0, 0), &[self.connector], Some(m))?;
        self.current = m;
        self.info.mode = mode;
        log::info!("display: now {}", mode.label());
        Ok(())
    }
}

impl KmsDisplay {
    /// Two new black scanout buffers: 10-bit (XRGB2101010) if `deep`.
    fn new_buffers(&self, size: (u32, u32), deep: bool) -> io::Result<Buffers> {
        let (b0, f0, m0) = scanout_buffer(&self.card, size, deep)?;
        match scanout_buffer(&self.card, size, deep) {
            Ok((b1, f1, m1)) => Ok(([b0, b1], [f0, f1], [m0, m1])),
            Err(e) => {
                drop(m0);
                let _ = self.card.destroy_framebuffer(f0);
                let _ = self.card.destroy_dumb_buffer(b0);
                Err(e)
            }
        }
    }

    fn destroy_buffers(&self, (buffers, fbs, maps): Buffers) {
        // Unmapped (dropped) before the buffers go.
        drop(maps);
        for (fb, db) in fbs.into_iter().zip(buffers) {
            let _ = self.card.destroy_framebuffer(fb);
            let _ = self.card.destroy_dumb_buffer(db);
        }
    }

    /// Show `bufs` (the first one, black) in `mode`, and free the old ones.
    fn install_buffers(&mut self, bufs: Buffers, mode: drm::control::Mode) -> io::Result<()> {
        if let Err(e) = self.card.set_crtc(
            self.crtc,
            Some(bufs.1[0]),
            (0, 0),
            &[self.connector],
            Some(mode),
        ) {
            self.destroy_buffers(bufs);
            return Err(e);
        }
        let (buffers, fbs, maps) = bufs;
        let old = (
            std::mem::replace(&mut self.buffers, buffers),
            std::mem::replace(&mut self.fbs, fbs),
            std::mem::replace(&mut self.maps, maps),
        );
        self.destroy_buffers(old);
        self.back = if self.present == Present::Flip { 1 } else { 0 };
        self.gpu_off_screen();
        // New and black: not stale, the caller draws everything again.
        self.dumb_stale = false;
        self.prev_damage.clear();
        self.last_flip = None;
        self.current = mode;
        Ok(())
    }

    fn set_conn_prop(&self, name: &str, value: u64) -> io::Result<()> {
        let prop = find_prop(&self.card, self.connector, name).ok_or_else(|| {
            io::Error::other(format!("the driver has no {name} property on this output"))
        })?;
        self.card.set_property(self.connector, prop, value)
    }

    /// Playback's output in one go: the mode (`Some`: switch to it) and the
    /// HDR signal (`Some`: switch to it), in a single atomic commit so the
    /// TV resyncs once, not once for each. Without the atomic API, or if
    /// the driver refuses the commit, one after the other as before.
    /// Returns how each went.
    pub fn switch_output(
        &mut self,
        mode: Option<Mode>,
        hdr: Option<(Eotf, Mastering)>,
    ) -> (io::Result<()>, io::Result<()>) {
        let mode = mode.filter(|m| *m != self.info.mode);
        if mode.is_none() && hdr.is_none() {
            return (Ok(()), Ok(()));
        }
        if self.planes.is_some() && mode.is_some() && hdr.is_some() {
            match self.commit_output(mode, hdr) {
                Ok(()) => return (Ok(()), Ok(())),
                Err(e) => log::warn!(
                    "display: mode and HDR in one commit refused ({e}); one after the other"
                ),
            }
        }
        let m = mode.map_or(Ok(()), |m| self.set_mode(m));
        let h = hdr.map_or(Ok(()), |s| self.set_hdr(Some(s)));
        (m, h)
    }

    /// The mode and the HDR signal in one modeset (see `switch_output`):
    /// the CRTC's mode, the connector's `max bpc`, `Colorspace` and HDR
    /// metadata, and new 10-bit buffers on the primary plane.
    fn commit_output(
        &mut self,
        mode: Option<Mode>,
        hdr: Option<(Eotf, Mastering)>,
    ) -> io::Result<()> {
        use drm::control::property::Value;
        use drm::control::AtomicCommitFlags;
        self.leave_planes()?;
        let target = mode.unwrap_or(self.info.mode);
        let m = *self
            .drm_modes
            .iter()
            .find(|d| to_mode(d) == target)
            .ok_or_else(|| io::Error::other("mode not offered by the display"))?;
        let (eotf, mastering) = hdr.ok_or_else(|| io::Error::other("no HDR signal"))?;
        if !self.info.hdr_metadata {
            return Err(io::Error::other(
                "the driver can't send HDR metadata on this output",
            ));
        }
        if self.info.max_bpc.is_none_or(|(_, max)| max < 10) {
            return Err(io::Error::other("the output can't send 10 bits per colour"));
        }
        let bt2020 = enum_value(&self.card, self.connector, "Colorspace", "BT2020_RGB")
            .ok_or_else(|| {
                io::Error::other("the driver can't signal BT.2020 colours on this output")
            })?;
        let missing = |name: &str| io::Error::other(format!("no {name} property"));
        let crtc_prop =
            |name: &str| find_prop(&self.card, self.crtc, name).ok_or_else(|| missing(name));
        let conn_prop =
            |name: &str| find_prop(&self.card, self.connector, name).ok_or_else(|| missing(name));
        let (mode_id, active) = (crtc_prop("MODE_ID")?, crtc_prop("ACTIVE")?);
        let (crtc_id, bpc, colorspace, metadata) = (
            conn_prop("CRTC_ID")?,
            conn_prop("max bpc")?,
            conn_prop("Colorspace")?,
            conn_prop("HDR_OUTPUT_METADATA")?,
        );
        let (w, h) = target.size();
        let bufs = self.new_buffers((w, h), true)?;
        let blob = |data: &[u8]| -> io::Result<u64> {
            match self.card.create_property_blob(data)? {
                Value::Blob(id) => Ok(id),
                _ => unreachable!("create_property_blob makes blobs"),
            }
        };
        let mode_blob = match self.card.create_property_blob(&m) {
            Ok(Value::Blob(id)) => id,
            Ok(_) => unreachable!("create_property_blob makes blobs"),
            Err(e) => {
                self.destroy_buffers(bufs);
                return Err(e);
            }
        };
        let hdr_blob = match blob(&hdr::output_metadata(eotf, &mastering)) {
            Ok(b) => b,
            Err(e) => {
                let _ = self.card.destroy_property_blob(mode_blob);
                self.destroy_buffers(bufs);
                return Err(e);
            }
        };
        let planes = self.planes.as_ref().expect("checked by switch_output");
        let mut req = planes.request_ui_only(self.crtc, (w, h), bufs.1[0]);
        req.add_raw_property(self.crtc.into(), mode_id, mode_blob);
        req.add_raw_property(self.crtc.into(), active, 1);
        req.add_raw_property(self.connector.into(), crtc_id, u32::from(self.crtc) as u64);
        req.add_raw_property(self.connector.into(), bpc, 10);
        req.add_raw_property(self.connector.into(), colorspace, bt2020);
        req.add_raw_property(self.connector.into(), metadata, hdr_blob);
        let r = self
            .card
            .atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req);
        // The kernel holds what it uses: the mode's blob can go either way.
        let _ = self.card.destroy_property_blob(mode_blob);
        if let Err(e) = r {
            let _ = self.card.destroy_property_blob(hdr_blob);
            self.destroy_buffers(bufs);
            return Err(e);
        }
        // What it now is: the new buffers on screen, this mode, this signal.
        let (buffers, fbs, maps) = bufs;
        let old = (
            std::mem::replace(&mut self.buffers, buffers),
            std::mem::replace(&mut self.fbs, fbs),
            std::mem::replace(&mut self.maps, maps),
        );
        self.destroy_buffers(old);
        self.back = if self.present == Present::Flip { 1 } else { 0 };
        self.gpu_off_screen();
        self.dumb_stale = false;
        self.prev_damage.clear();
        self.last_flip = None;
        self.current = m;
        self.info.mode = target;
        self.sdr_bpc = self.sdr_bpc.or(self.info.max_bpc.map(|(v, _)| v));
        if let Some(old) = self.hdr_blob.replace(hdr_blob) {
            let _ = self.card.destroy_property_blob(old);
        }
        self.hdr = Some(SdrInHdr::new(eotf));
        log::info!(
            "display: now {} with an HDR signal ({eotf:?}, mastering {:.0}/{:.4} nits, MaxCLL {}, MaxFALL {}), in one modeset",
            target.label(),
            mastering.max_nits,
            mastering.min_nits,
            mastering.max_cll,
            mastering.max_fall
        );
        Ok(())
    }

    /// Switch the TV to an HDR signal for HDR video (`Some`), or back to
    /// SDR (`None`): 10 bits per colour (`max bpc`), BT.2020 colorimetry
    /// (`Colorspace`) and the content's mastering metadata in the HDR
    /// infoframe (`HDR_OUTPUT_METADATA`), with new 10-bit buffers (black,
    /// like a mode change: redraw everything). The TV resyncs.
    pub fn set_hdr(&mut self, signal: Option<(Eotf, Mastering)>) -> io::Result<()> {
        self.leave_planes()?;
        let Some((eotf, mastering)) = signal else {
            if self.hdr.is_none() {
                return Ok(());
            }
            let bufs = self.new_buffers(self.size(), false)?;
            let colorspace =
                enum_value(&self.card, self.connector, "Colorspace", "Default").unwrap_or(0);
            let mut result = self.set_conn_prop("HDR_OUTPUT_METADATA", 0);
            result = result.and(self.set_conn_prop("Colorspace", colorspace));
            if let Some(bpc) = self.sdr_bpc.take() {
                result = result.and(self.set_conn_prop("max bpc", bpc));
            }
            if let Some(blob) = self.hdr_blob.take() {
                let _ = self.card.destroy_property_blob(blob);
            }
            self.hdr = None;
            let r = self.install_buffers(bufs, self.current);
            log::info!("display: SDR signal");
            return result.and(r);
        };
        if !self.info.hdr_metadata {
            return Err(io::Error::other(
                "the driver can't send HDR metadata on this output",
            ));
        }
        if self.info.max_bpc.is_none_or(|(_, max)| max < 10) {
            return Err(io::Error::other("the output can't send 10 bits per colour"));
        }
        let bt2020 = enum_value(&self.card, self.connector, "Colorspace", "BT2020_RGB")
            .ok_or_else(|| {
                io::Error::other("the driver can't signal BT.2020 colours on this output")
            })?;
        let bufs = self.new_buffers(self.size(), true)?;
        let blob = match self
            .card
            .create_property_blob(&hdr::output_metadata(eotf, &mastering))
        {
            Ok(drm::control::property::Value::Blob(id)) => id,
            Ok(_) => unreachable!("create_property_blob makes blobs"),
            Err(e) => {
                self.destroy_buffers(bufs);
                return Err(e);
            }
        };
        let sdr_bpc = self.sdr_bpc.or(self.info.max_bpc.map(|(v, _)| v));
        let r = self
            .set_conn_prop("max bpc", 10)
            .and_then(|_| self.set_conn_prop("Colorspace", bt2020))
            .and_then(|_| self.set_conn_prop("HDR_OUTPUT_METADATA", blob));
        if let Err(e) = r {
            // Back to how it was.
            let _ = self.set_conn_prop("HDR_OUTPUT_METADATA", self.hdr_blob.unwrap_or(0));
            if self.hdr.is_none() {
                let _ = self.set_conn_prop(
                    "Colorspace",
                    enum_value(&self.card, self.connector, "Colorspace", "Default").unwrap_or(0),
                );
                if let Some(bpc) = sdr_bpc {
                    let _ = self.set_conn_prop("max bpc", bpc);
                }
            }
            let _ = self.card.destroy_property_blob(blob);
            self.destroy_buffers(bufs);
            return Err(e);
        }
        if let Some(old) = self.hdr_blob.replace(blob) {
            let _ = self.card.destroy_property_blob(old);
        }
        self.sdr_bpc = sdr_bpc;
        self.hdr = Some(SdrInHdr::new(eotf));
        self.install_buffers(bufs, self.current)?;
        log::info!(
            "display: HDR signal ({eotf:?}, mastering {:.0}/{:.4} nits, MaxCLL {}, MaxFALL {})",
            mastering.max_nits,
            mastering.min_nits,
            mastering.max_cll,
            mastering.max_fall
        );
        Ok(())
    }
}

impl KmsDisplay {
    /// Make a decoder surface (the player's DMA-BUFs, dup'ed into this
    /// process: one fd per plane, shared by planes of one buffer) a
    /// framebuffer for the video plane.
    pub fn import_video(
        &self,
        fds: &[std::os::fd::BorrowedFd<'_>],
        d: &Dmabuf,
    ) -> io::Result<VideoFb> {
        planes::import(&self.card, fds, d)
    }

    /// Let go of a video framebuffer once the screen no longer shows it.
    pub fn release_video(&mut self, f: VideoFb) {
        self.retired.push(f);
    }

    /// The UI plane's back buffer (ARGB8888, premultiplied; colours in the
    /// HDR signal while in HDR) and its stride in pixels: draw the UI here,
    /// then present with [`UiPlane::New`].
    pub fn ui_plane_buffer(&mut self) -> io::Result<(&mut [u32], usize)> {
        if self.ui_bufs.is_none() {
            let size = self.size();
            let (b0, f0, m0) = argb_buffer(&self.card, size)?;
            let (b1, f1, m1) = match argb_buffer(&self.card, size) {
                Ok(b) => b,
                Err(e) => {
                    drop(m0);
                    let _ = self.card.destroy_framebuffer(f0);
                    let _ = self.card.destroy_dumb_buffer(b0);
                    return Err(e);
                }
            };
            self.ui_bufs = Some(([b0, b1], [f0, f1], [m0, m1]));
            self.ui_front = 0;
        }
        let back = self.ui_front ^ 1;
        let bufs = self.ui_bufs.as_mut().unwrap();
        use drm::buffer::Buffer;
        let stride = bufs.0[back].pitch() as usize / 4;
        Ok((bufs.2[back].pixels(), stride))
    }

    fn plane_request(
        &self,
        video: &Placement,
        ui: UiPlane,
        ui_fence: Option<BorrowedFd<'_>>,
    ) -> Option<drm::control::atomic::AtomicModeReq> {
        let planes = self.planes.as_ref()?;
        let gpu = |key: u64| {
            self.gpu_fbs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, fb)| *fb)
        };
        let ui_fb = match (ui, &self.ui_bufs) {
            (UiPlane::Off, _) => None,
            (UiPlane::Gpu(b), _) => gpu(b.key),
            (UiPlane::Same, _) if !self.ui_on => None,
            (UiPlane::Same, _) if self.ui_gpu_front.is_some() => self.ui_gpu_front.and_then(gpu),
            (UiPlane::Same, Some(b)) => Some(b.1[self.ui_front]),
            (UiPlane::New, Some(b)) => Some(b.1[self.ui_front ^ 1]),
            (_, None) => None,
        };
        Some(planes.request(self.crtc, self.size(), video, ui_fb, ui_fence))
    }

    /// Whether the display takes this frame on the video plane (the format,
    /// the scaling), with the UI plane on: nothing is shown.
    pub fn test_planes(&self, video: &Placement) -> io::Result<()> {
        use drm::control::AtomicCommitFlags;
        let req = self
            .plane_request(video, UiPlane::Off, None)
            .ok_or_else(|| io::Error::other("no video planes"))?;
        self.card.atomic_commit(AtomicCommitFlags::TEST_ONLY, req)
    }

    /// Show `video` on the video plane and the UI over it, and wait until
    /// it is on screen. Video framebuffers let go of are destroyed then.
    ///
    /// `ui_fence` (with [`UiPlane::Gpu`]): signals when the GPU is done
    /// drawing the UI buffer; the display waits for it where the UI plane
    /// takes fences, else the CPU does first.
    pub fn present_planes(
        &mut self,
        video: &Placement,
        ui: UiPlane,
        ui_fence: Option<BorrowedFd<'_>>,
    ) -> io::Result<()> {
        if let UiPlane::Gpu(b) = ui {
            self.gpu_fb(&b, true)?;
        }
        let ui_fence = ui_fence.filter(|_| matches!(ui, UiPlane::Gpu(_)));
        let fence_in_commit = self.planes.as_ref().is_some_and(|p| p.ui_takes_fence());
        if let (Some(f), false) = (ui_fence, fence_in_commit) {
            wait_fence(f);
        }
        let req = self
            .plane_request(video, ui, ui_fence.filter(|_| fence_in_commit))
            .ok_or_else(|| io::Error::other("no video planes"))?;
        self.atomic_flip(req)?;
        self.in_planes = true;
        self.gpu_off_screen();
        match ui {
            UiPlane::Off => {
                self.ui_on = false;
                self.ui_gpu_off();
            }
            UiPlane::New if self.ui_bufs.is_some() => {
                self.ui_front ^= 1;
                self.ui_on = true;
                self.ui_gpu_off();
            }
            UiPlane::Gpu(b) => {
                self.ui_on = true;
                if let Some(old) = self.ui_gpu_front.replace(b.key) {
                    self.released.push(old);
                }
            }
            _ => {}
        }
        for f in self.retired.drain(..) {
            planes::release(&self.card, f);
        }
        Ok(())
    }

    /// Commit `req` as a page flip and wait until it is on screen.
    fn atomic_flip(&mut self, req: drm::control::atomic::AtomicModeReq) -> io::Result<()> {
        use drm::control::AtomicCommitFlags;
        let period = Duration::from_secs_f64(1.0 / self.info.mode.refresh.max(1.0));
        let deadline = Instant::now() + period.min(FLIP_WAIT);
        loop {
            // A late event still belongs to the previous flip. Drain it before
            // submitting another one so wait_flip can't mistake it for ours.
            let result = if self.flip_pending && !self.read_flip(Duration::ZERO)? {
                Err(io::Error::from_raw_os_error(libc::EBUSY))
            } else {
                self.card.atomic_commit(
                    AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK,
                    req.clone(),
                )
            };
            match result {
                Ok(()) => break,
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    // The driver may still be finishing the previous commit,
                    // even after its flip event. Give it one refresh to finish
                    // before the caller falls back.
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(e);
                    }
                    std::thread::sleep(left.min(Duration::from_millis(1)));
                }
                Err(e) => return Err(e),
            }
        }
        self.wait_flip()
    }

    /// Back to the UI alone on the primary plane (black until the UI is
    /// drawn again: the caller redraws everything), the UI plane off, its
    /// buffers and every video framebuffer let go of.
    pub fn leave_planes(&mut self) -> io::Result<()> {
        // Every mode or HDR change comes through here first.
        self.settle_flip();
        if !self.in_planes {
            self.drop_plane_buffers();
            return Ok(());
        }
        let Some(planes) = self.planes.as_ref() else {
            return Ok(());
        };
        let back = self.back;
        self.maps[back].pixels().fill(0);
        let req = planes.request_ui_only(self.crtc, self.size(), self.fbs[back]);
        // A blocking commit: done once the screen shows it.
        self.card
            .atomic_commit(drm::control::AtomicCommitFlags::empty(), req)?;
        self.in_planes = false;
        self.gpu_off_screen();
        self.dumb_stale = false;
        self.ui_on = false;
        self.ui_gpu_off();
        if self.present == Present::Flip {
            self.back ^= 1;
        }
        self.prev_damage.clear();
        self.drop_plane_buffers();
        log::info!("display: video plane off");
        Ok(())
    }

    /// The GPU's UI plane buffer left the screen: back to the caller.
    fn ui_gpu_off(&mut self) {
        if let Some(k) = self.ui_gpu_front.take() {
            self.released.push(k);
        }
    }

    fn drop_plane_buffers(&mut self) {
        for f in self.retired.drain(..) {
            planes::release(&self.card, f);
        }
        if let Some((buffers, fbs, maps)) = self.ui_bufs.take() {
            drop(maps);
            for (fb, db) in fbs.into_iter().zip(buffers) {
                let _ = self.card.destroy_framebuffer(fb);
                let _ = self.card.destroy_dumb_buffer(db);
            }
        }
    }
}

impl Drop for KmsDisplay {
    fn drop(&mut self) {
        let _ = self.leave_planes();
        for (_, fb) in self.gpu_fbs.drain(..) {
            let _ = self.card.destroy_framebuffer(fb);
        }
        for (fb, db) in self.fbs.iter().zip(self.buffers.iter()) {
            let _ = self.card.destroy_framebuffer(*fb);
            let _ = self.card.destroy_dumb_buffer(*db);
        }
    }
}

/// Wait for a fence (a sync_file: readable once it signals), but not
/// forever: a GPU that hangs must not freeze the screen (the kernel resets
/// it and signals the fence with an error).
fn wait_fence(fence: BorrowedFd<'_>) {
    use std::os::fd::AsRawFd;
    let mut pfd = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let r = unsafe { libc::poll(&mut pfd, 1, left.as_millis() as i32) };
        if r >= 0
            || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            || left.is_zero()
        {
            if r == 0 {
                log::warn!("display: the GPU's fence didn't signal in a second; showing the frame");
            }
            return;
        }
    }
}

/// A black scanout buffer, XRGB8888 or (`deep`) XRGB2101010, its
/// framebuffer, and its mapping.
fn scanout_buffer(
    card: &Card,
    (w, h): (u32, u32),
    deep: bool,
) -> io::Result<(DumbBuffer, framebuffer::Handle, Mapping)> {
    use drm::buffer::DrmFourcc;
    let format = if deep {
        DrmFourcc::Xrgb2101010
    } else {
        DrmFourcc::Xrgb8888
    };
    let mut db = card.create_dumb_buffer((w, h), format, 32)?;
    let mapping = {
        let mut map = card.map_dumb_buffer(&mut db)?;
        let bytes: &mut [u8] = map.as_mut();
        // Start black: same as what the TV shows while it syncs.
        bytes.fill(0);
        let m = Mapping {
            ptr: bytes.as_mut_ptr(),
            len: bytes.len(),
        };
        // Kept mapped: `Mapping` unmaps it when the buffer goes.
        std::mem::forget(map);
        m
    };
    // Depth 30 is XRGB2101010 for the legacy call.
    let fb = match card.add_framebuffer(&db, if deep { 30 } else { 24 }, 32) {
        Ok(fb) => fb,
        Err(e) => {
            drop(mapping);
            let _ = card.destroy_dumb_buffer(db);
            return Err(e);
        }
    };
    Ok((db, fb, mapping))
}

/// A framebuffer for a buffer the GPU drew: its handles are the card's
/// (not closed here: the GPU's allocator owns them). ARGB is shown as XRGB
/// unless `alpha` (the UI plane over video): the UI alone is opaque, the
/// primary plane may not blend.
/// `modifiers`: the driver takes framebuffer modifiers (DRM_CAP_ADDFB2_MODIFIERS;
/// virtio-gpu doesn't): without, only a linear or implicit layout can be shown.
fn gpu_framebuffer(
    card: &Card,
    b: &GpuBuffer,
    modifiers: bool,
    alpha: bool,
) -> io::Result<framebuffer::Handle> {
    use drm::buffer::{DrmFourcc, DrmModifier, Handle as BufferHandle, PlanarBuffer};
    struct Planar<'a>(&'a GpuBuffer, DrmFourcc, bool);
    impl PlanarBuffer for Planar<'_> {
        fn size(&self) -> (u32, u32) {
            (self.0.width, self.0.height)
        }
        fn format(&self) -> DrmFourcc {
            self.1
        }
        fn modifier(&self) -> Option<DrmModifier> {
            (self.2 && self.0.modifier != planes::MOD_INVALID)
                .then(|| DrmModifier::from(self.0.modifier))
        }
        fn pitches(&self) -> [u32; 4] {
            self.0.pitches
        }
        fn handles(&self) -> [Option<BufferHandle>; 4] {
            std::array::from_fn(|i| {
                (i < self.0.planes as usize)
                    .then(|| std::num::NonZeroU32::new(self.0.handles[i]))
                    .flatten()
                    .map(BufferHandle::from)
            })
        }
        fn offsets(&self) -> [u32; 4] {
            self.0.offsets
        }
    }
    let fourcc = match b.fourcc {
        f if alpha => f,
        f if f == u32::from_le_bytes(*b"AR24") => u32::from_le_bytes(*b"XR24"),
        f if f == u32::from_le_bytes(*b"AR30") => u32::from_le_bytes(*b"XR30"),
        f => f,
    };
    let format = DrmFourcc::try_from(fourcc)
        .map_err(|_| io::Error::other(format!("unknown DRM format {fourcc:#x}")))?;
    // Linear (0) or implicit: fine without saying so.
    if !modifiers && b.modifier != 0 && b.modifier != planes::MOD_INVALID {
        return Err(io::Error::other("the driver takes no modifiers"));
    }
    let flags = if modifiers && b.modifier != planes::MOD_INVALID {
        drm::control::FbCmd2Flags::MODIFIERS
    } else {
        drm::control::FbCmd2Flags::empty()
    };
    card.add_planar_framebuffer(&Planar(b, format, modifiers), flags)
}

/// "XR24", "NV12": a DRM format's name.
fn fourcc_name(f: u32) -> String {
    f.to_le_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// The modifiers an IN_FORMATS blob (struct drm_format_modifier_blob)
/// lists for `fourcc`.
fn in_formats_modifiers(blob: &[u8], fourcc: u32) -> Vec<u64> {
    let u32_at = |o: usize| {
        blob.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let u64_at = |o: usize| {
        blob.get(o..o + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    };
    let (Some(nf), Some(fo), Some(nm), Some(mo)) = (u32_at(8), u32_at(12), u32_at(16), u32_at(20))
    else {
        return Vec::new();
    };
    let Some(index) = (0..nf as usize).find(|&i| u32_at(fo as usize + i * 4) == Some(fourcc))
    else {
        return Vec::new();
    };
    // struct drm_format_modifier: u64 formats (a bitmask of the formats
    // from `offset` on), u32 offset, u32 pad, u64 modifier.
    (0..nm as usize)
        .filter_map(|i| {
            let at = mo as usize + i * 24;
            let (mask, offset, modifier) =
                (u64_at(at)?, u32_at(at + 8)? as usize, u64_at(at + 16)?);
            (index >= offset && index < offset + 64 && mask & (1 << (index - offset)) != 0)
                .then_some(modifier)
        })
        .collect()
}

/// A clear ARGB8888 buffer for the UI plane, its framebuffer, its mapping.
fn argb_buffer(
    card: &Card,
    (w, h): (u32, u32),
) -> io::Result<(DumbBuffer, framebuffer::Handle, Mapping)> {
    use drm::buffer::DrmFourcc;
    let mut db = card.create_dumb_buffer((w, h), DrmFourcc::Argb8888, 32)?;
    let mapping = {
        let mut map = card.map_dumb_buffer(&mut db)?;
        let bytes: &mut [u8] = map.as_mut();
        bytes.fill(0);
        let m = Mapping {
            ptr: bytes.as_mut_ptr(),
            len: bytes.len(),
        };
        std::mem::forget(map);
        m
    };
    // Depth 32 with 32 bpp is ARGB8888 for the legacy call.
    match card.add_framebuffer(&db, 32, 32) {
        Ok(fb) => Ok((db, fb, mapping)),
        Err(e) => {
            drop(mapping);
            let _ = card.destroy_dumb_buffer(db);
            Err(e)
        }
    }
}

/// Rectangles (x1, y1, x2, y2) to copy into the buffer about to be shown:
/// this frame's damage, plus, with two flipped buffers, last frame's
/// (that buffer is two frames old). Clamped to the screen.
pub fn copy_rects(
    damage: &[(i32, i32, u32, u32)],
    older: &[(i32, i32, u32, u32)],
    w: u32,
    h: u32,
) -> Vec<(usize, usize, usize, usize)> {
    damage
        .iter()
        .chain(older)
        .filter_map(|&(x, y, dw, dh)| {
            let x1 = x.clamp(0, w as i32) as usize;
            let y1 = y.clamp(0, h as i32) as usize;
            let x2 = (x + dw as i32).clamp(0, w as i32) as usize;
            let y2 = (y + dh as i32).clamp(0, h as i32) as usize;
            (x2 > x1 && y2 > y1).then_some((x1, y1, x2, y2))
        })
        .collect()
}

fn copy_into(
    dst: &mut [u32],
    dst_stride: usize,
    src: &[u32],
    src_stride: usize,
    rects: &[(usize, usize, usize, usize)],
) {
    for &(x1, y1, x2, y2) in rects {
        for row in y1..y2 {
            dst[row * dst_stride + x1..row * dst_stride + x2]
                .copy_from_slice(&src[row * src_stride + x1..row * src_stride + x2]);
        }
    }
}

fn find_prop<T: drm::control::ResourceHandle>(
    card: &Card,
    obj: T,
    name: &str,
) -> Option<drm::control::property::Handle> {
    let props = card.get_properties(obj).ok()?;
    let (handles, _) = props.as_props_and_values();
    handles.iter().copied().find(|h| {
        card.get_property(*h)
            .is_ok_and(|i| i.name().to_bytes() == name.as_bytes())
    })
}

fn prop_value<T: drm::control::ResourceHandle>(card: &Card, obj: T, name: &str) -> Option<u64> {
    let props = card.get_properties(obj).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles
        .iter()
        .zip(values)
        .find(|(h, _)| {
            card.get_property(**h)
                .is_ok_and(|i| i.name().to_bytes() == name.as_bytes())
        })
        .map(|(_, v)| *v)
}

/// The raw value of `value` in the enum property `name`.
fn enum_value<T: drm::control::ResourceHandle>(
    card: &Card,
    obj: T,
    name: &str,
    value: &str,
) -> Option<u64> {
    let prop = find_prop(card, obj, name)?;
    match card.get_property(prop).ok()?.value_type() {
        drm::control::property::ValueType::Enum(e) => e
            .values()
            .1
            .iter()
            .find(|v| v.name().to_bytes() == value.as_bytes())
            .map(|v| v.value()),
        _ => None,
    }
}

/// The upper bound of a range property.
fn prop_range_max<T: drm::control::ResourceHandle>(card: &Card, obj: T, name: &str) -> Option<u64> {
    let props = card.get_properties(obj).ok()?;
    let (handles, _) = props.as_props_and_values();
    let info = handles
        .iter()
        .filter_map(|h| card.get_property(*h).ok())
        .find(|i| i.name().to_bytes() == name.as_bytes())?;
    match info.value_type() {
        drm::control::property::ValueType::UnsignedRange(_, max) => Some(*max),
        _ => None,
    }
}

fn read_edid(card: &Card, conn: connector::Handle) -> Option<Edid> {
    let props = card.get_properties(conn).ok()?;
    let (handles, values) = props.as_props_and_values();
    for (h, v) in handles.iter().zip(values) {
        let info = card.get_property(*h).ok()?;
        if info.name().to_bytes() == b"EDID" && *v != 0 {
            let blob = card.get_property_blob(*v).ok()?;
            return match edid::parse(&blob) {
                Ok(e) => Some(e),
                Err(err) => {
                    log::warn!("display: unreadable EDID ({err:?})");
                    None
                }
            };
        }
    }
    None
}

/// The `/dev/dri/card*` whose connected outputs rank best in the policy's
/// `outputs` (laptops with two GPUs: the one the TV is plugged into).
pub fn find_card(policy: &DisplayPolicy) -> Option<std::path::PathBuf> {
    let mut cards: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("card"))
        })
        .collect();
    cards.sort();
    let best_rank = |p: &std::path::PathBuf| -> Option<usize> {
        let f = OpenOptions::new().read(true).write(true).open(p).ok()?;
        let card = Card(f);
        let res = card.resource_handles().ok()?;
        res.connectors()
            .iter()
            .filter_map(|&c| card.get_connector(c, false).ok())
            .filter(|i| i.state() == connector::State::Connected)
            .filter_map(|i| policy.output_rank(i.interface().as_str()))
            .min()
    };
    cards
        .into_iter()
        .filter_map(|p| best_rank(&p).map(|r| (r, p)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_formats_lists_a_formats_modifiers() {
        // Two formats (XR24, NV12), three modifiers: linear for both,
        // X-tiled for XR24 only, Y-tiled for NV12 only.
        let xr24 = u32::from_le_bytes(*b"XR24");
        let nv12 = u32::from_le_bytes(*b"NV12");
        let mut b = Vec::new();
        for v in [1u32, 0, 2, 24, 3, 32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&xr24.to_le_bytes());
        b.extend_from_slice(&nv12.to_le_bytes());
        for (mask, modifier) in [
            (0b11u64, 0u64),
            (0b01, 0x0100000000000001),
            (0b10, 0x0100000000000002),
        ] {
            b.extend_from_slice(&mask.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&modifier.to_le_bytes());
        }
        assert_eq!(in_formats_modifiers(&b, xr24), vec![0, 0x0100000000000001]);
        assert_eq!(in_formats_modifiers(&b, nv12), vec![0, 0x0100000000000002]);
        assert!(in_formats_modifiers(&b, 0x1234).is_empty());
        assert!(in_formats_modifiers(&b[..10], xr24).is_empty());
    }

    #[test]
    fn flip_time_comes_from_the_kernel_timestamp() {
        let now = Instant::now();
        let mono = Duration::from_secs(1000);
        // Flipped 7 ms before the event was read.
        assert_eq!(
            flip_instant(mono - Duration::from_millis(7), mono, now),
            now - Duration::from_millis(7)
        );
        // Nonsense timestamps: when the event was read.
        assert_eq!(flip_instant(Duration::ZERO, mono, now), now);
        assert_eq!(
            flip_instant(mono + Duration::from_millis(5), mono, now),
            now
        );
        assert_eq!(flip_instant(mono - Duration::from_secs(5), mono, now), now);
        // Same clock as Instant: a stamp taken now lands within a millisecond.
        let stamp = monotonic_now();
        let t = flip_instant(stamp, monotonic_now(), Instant::now());
        assert!(Instant::now().duration_since(t) < Duration::from_millis(5));
    }

    /// Two scanout buffers flipped every frame, a shadow frame changed in
    /// random rectangles: after every flip, the buffer on screen must equal
    /// the shadow exactly.
    #[test]
    fn flipped_buffers_always_show_the_whole_frame() {
        let (w, h, pitch) = (64u32, 48u32, 70usize); // pitch > width, like real buffers
        let mut shadow = vec![0u32; (w * h) as usize];
        let mut bufs = [
            vec![0u32; pitch * h as usize],
            vec![0u32; pitch * h as usize],
        ];
        let mut back = 1;
        let mut prev: Vec<(i32, i32, u32, u32)> = Vec::new();
        let mut seed = 0x2545F491u32;
        let mut rnd = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        for frame in 1..=500u32 {
            // Change one to three rectangles (some off the edge).
            let mut damage = Vec::new();
            for _ in 0..1 + rnd(3) {
                let (x, y) = (rnd(w + 8) as i32 - 4, rnd(h + 8) as i32 - 4);
                let (dw, dh) = (1 + rnd(20), 1 + rnd(20));
                for yy in y.max(0)..(y + dh as i32).min(h as i32) {
                    for xx in x.max(0)..(x + dw as i32).min(w as i32) {
                        shadow[(yy as u32 * w + xx as u32) as usize] = frame * 7919 + xx as u32;
                    }
                }
                damage.push((x, y, dw, dh));
            }
            let rects = copy_rects(&damage, &prev, w, h);
            copy_into(&mut bufs[back], pitch, &shadow, w as usize, &rects);
            prev = damage;
            // Flip: the back buffer is now on screen.
            let front = back;
            back ^= 1;
            for y in 0..h as usize {
                assert_eq!(
                    &bufs[front][y * pitch..y * pitch + w as usize],
                    &shadow[y * w as usize..(y + 1) * w as usize],
                    "frame {frame}, row {y}"
                );
            }
        }
    }

    #[test]
    fn without_last_frame_the_back_buffer_would_be_stale() {
        // The same scenario, forgetting last frame's damage, must fail:
        // proves the test above can catch the mistake.
        let (w, h) = (8u32, 1u32);
        let mut shadow = vec![0u32; 8];
        let mut bufs = [vec![0u32; 8], vec![0u32; 8]];
        shadow[0] = 1; // frame 1 changes pixel 0, drawn into buffer 1
        copy_into(
            &mut bufs[1],
            8,
            &shadow,
            8,
            &copy_rects(&[(0, 0, 1, 1)], &[], w, h),
        );
        shadow[7] = 2; // frame 2 changes pixel 7, drawn into buffer 0
        copy_into(
            &mut bufs[0],
            8,
            &shadow,
            8,
            &copy_rects(&[(7, 0, 1, 1)], &[], w, h),
        );
        assert_ne!(bufs[0], shadow, "buffer 0 misses frame 1's change");
    }
}
