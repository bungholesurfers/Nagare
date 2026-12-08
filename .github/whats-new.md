<!-- 0.3.0's notes, written as native/docs/release-notes.md says. A draft until the release is tagged: check every
line against `git log v0.2.0..HEAD` first. No speed claims until 0.2.0's release and this one's PGO build are measured
side by side, each with its own defaults, the GPU locked at 1200 MHz (`cargo xtask perf --exe`). -->
The PS3's own boot logo, three layers of flakes on the wave, and Direct3D 12 for HDR.

## Highlights

- **The boot logo.** The PS3's own, from firmware Nagare can now download from Sony itself.
- **Flakes.** Three layers of glints in the wave's sheet, each with its own switch and strength.
- **Direct3D 12.** A third GPU renderer, for HDR on displays Vulkan's driver offers none on.

### The boot logo

- **From your firmware.** `coldboot.raf` plays over the XMB's start (`firmwareBootLogo`) on every renderer. Nagare runs the scene's own script, as the console's `raf.sprx` does; its light and fades match RPCS3's captures to four decimals.
- **As shipped, or as designed.** `raf.sprx` (2.70 and 4.93) reads one control point of its curves from the wrong slot, so the glow swells almost linearly where its numbers ask for a flash. `bootLogoCurve` draws either; As shipped is the default.
- **Yours.** `bootLogoAlign` puts it right (as the console does), centred or left, and a `boot-image.png` beside the config plays in its place (`bootLogoImage`).

### Rising Sun

- **Three layers of flakes,** each with its own switch and `sunFlakesOpacity`: the first as before, the second lying flat in the sheet with broader glints, the third broader and fainter still. Your flake settings carry over as the first layer's, and flakes you had turned off stay off.
- **Quieter defaults.** Maru-chan no longer catches the sun's star glint (`sunGlintMaru` 0), star glints are 0.5% of the screen's height (`sunGlintStarSize`, 3 before), and the glare's streaks reach 20% (10 before).
- `sunFlakes` moves in steps of 0.01, and `sunFlakeDensity` goes to 20000.

### HDR

- **Direct3D 12** (Windows). The Vulkan renderer through wgpu's D3D12 backend. It takes HDR on any display Windows runs in HDR, where NVIDIA's Vulkan driver offers it only on displays it drives. It stands between Vulkan and OpenGL when a renderer fails, and runs the wave in single precision.
- **Highlights.** `hdrHighlights` (0.5) takes the brightest highlights, above `hdrHighlightKnee` times paper white, towards the display's peak, scaled to its headroom so one setting looks alike at 600 or 2000 nits. `hdrHighlightMaxNits` caps them.
- When Vulkan gets no HDR surface for a display Windows runs in HDR, the Post tab says so and points to Direct3D 12.

### Rendering

- **No shader checks.** Vulkan's and Direct3D 12's shaders run without the bounds and loop checks wgpu writes into them. `shaderChecks` (Resources) puts them back.
- **The glare.** Its cells and streaks skip work that can't change the picture.
- Neither changes OpenGL's frames by a byte. Vulkan's differ by at most 3 levels on a handful of pixels.

### Starting up

- **A clean slate.** After the epilepsy warning, the benchmark or the card, the XMB's start plays exactly as a start without them. It used to carry on from the scene behind them: by 8 s the sun stood elsewhere.
- **No white.** A window opens black while its renderer starts (up to 2 s on Direct3D 12), with a dark title bar. Switching renderers as the wallpaper keeps the old picture up until the new one draws.
- **Windows' automatic sign-in.** When Windows signs you in and locks the session itself, after an update say, Nagare shows black and starts nothing until you unlock.
- After the XMB's start, the sun takes 7 s to reach the time of day (`startSunSec`, 4 before).
- A benchmark run on the CPU runs again, for 5 s, once Nagare draws on a GPU, so one bad moment doesn't cap you at 30. The software renderer's result stays up long enough to read, and windows are minimized for a benchmark only on the first start.
- Maru-chan no longer shows as a black silhouette while the scene fades in.

### Your firmware

- **Download from Sony.** Scene → Firmware fetches the update file from Sony's server, as a PS3 does, and takes it apart in memory; Update from Sony fetches only a version you don't have. An update file you already have works too.
- **Checked.** Sony serves the list and the update over plain HTTP, so Nagare takes only a version it knows, never one older than yours, and only the very file Sony published (its size and SHA-1). Only the files Nagare reads are copied, in the firmware's own layout.
- A damaged copy can't crash Nagare: the readers cap what a file's sizes can ask for, and the boot logo's script runs within limits.
- `nagare-pup`, which reads the update file, is written from psdevwiki's format pages, not from any other tool's code.

### Settings and network

- **Less nagging.** Windows' notification comes once per version, not at every start. Later puts the card away for 3 days, and Skip this version drops that version until a newer one comes.
- From the next update on, the card and the settings list its highlights, signed with its installer.
- **SOCKS5.** A proxy for Software Update and the firmware's download, each on its own switch (`socks5h://` resolves names at the proxy). Nothing set to use it goes without it; it is kept in `network.json`, not the config. `ALL_PROXY` and `HTTPS_PROXY` are no longer followed.
- Software Update at the top of the settings is laid out again: Check Now, the channel, Keep up to date, and Reinstall under More.
- The Post and Resources tabs sound the system's OK as they turn their overlays on, as a finished notice does, not its NG.

### Notes

- Built with fat LTO and a PGO profile recorded for this version.
- Software Update's manifest is now signed in a release job of its own, which builds only the signing tool: none of the rest's build code runs where the release key is.
- The installer and the portable zip now carry the licence, `LICENSE.txt`, and the third-party notices,
  `THIRD-PARTY-NOTICES.txt`: the licences of the 233 crates and the fonts compiled in, and of the code ported
  from Gran Turismo 7's tone mapping sample and AMD's CAS.
