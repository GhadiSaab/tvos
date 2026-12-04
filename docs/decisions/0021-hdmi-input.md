# 0021: HDMI input through a capture device

**Decision.** HDMI ports on PC graphics cards send video out. To watch a
console or another HDMI source, connect it to a V4L2 capture device and
open HDMI from Home or All apps. One device opens automatically. With
several devices, choose one. The HDMI app waits for a device if none
are present.

## Discovery

devd subscribes to kernel video4linux and sound uevents before coldplug.
It queries per-node V4L2 capabilities and lists streaming video capture
nodes with a policy-supported pixel format. Output, metadata and
memory-to-memory nodes are excluded. Many USB HDMI bridges identify as
generic UVC cameras. The policy admits generic UVC nodes by default, so
a UVC webcam can also appear in the list. The shell opens a device only
while someone is using the HDMI app. Native capture inputs are identified
by the driver's HDMI connector name or digital-video timing capability.
Use `extra_capture_buses` for a driver whose capture node lacks both.

devd pairs a capture PCM with the video node only when they have the
same physical USB device in sysfs, or the same backing device for
non-USB capture. An ambiguous match gives video only. A bus-specific
PCM override in `policy/hdmi-input.toml` can select an explicit input.
Audio appearing or disappearing updates the inventory without polling.

## Live playback

The player has a live session separate from file decoding. It streams
V4L2 MMAP buffers, chooses a capture mode from policy, and converts
MJPEG or raw frames to letterboxed BGRX in the existing shared ring.
The file player's two-second queue is for continuous playback and
seekable media. In live viewing that queue would delay every game input.
The live session discards obsolete capture frames and the shell shows
the newest available frame at refresh. It keeps the UI display mode and
uses the CPU composition path from decision 0017.

A paired capture PCM is opened through ALSA's plug layer for sample
rate and channel conversion to the active stereo PCM sink. Audio has a
short buffer of its own and never drives the video clock. The output's
volume rules from decision 0015 still apply, including software gain
ramps for PCM-only outputs and CEC when the receiver owns volume.

The player restarts streaming on a V4L2 source change or when capture
stalls. While waiting it hides the last picture and stops audio. A
removed device returns the app to its input list or waiting screen.
Back and Home close the video and PCM handles. The Info overlay shows
the negotiated capture format and queue and timing information.
Diagnostics keeps the most recent signal while the shell is running.

## Limits

This is progressive SDR video and stereo PCM. It supports unencrypted HDMI
sources through drivers that expose compatible V4L2 streaming formats.
Capture and display have independent refresh clocks. A bridge that
keeps sending a placeholder or frozen picture on signal loss can only
be reported as streaming unless it also reports a loss event or status.
HDCP-encrypted pictures, HDR, VRR, and receiver-grade A/V lip-sync are
outside this version. PCIe or built-in capture requires a driver in the
board kernel and may require a media graph configured by that driver.
