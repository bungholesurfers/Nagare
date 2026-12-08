//! The display the scene window is on, as Windows describes it through DXGI: whether it runs HDR, and how bright it
//! goes - its peak, what it holds over the whole screen, and its black. `hdr.rs` takes the peak for the tone curve
//! when `hdrPeak` leaves it to the display, and the panel and the start-up line show it. Read once per renderer
//! made, which is when the window exists; nothing on other platforms.

/// What the display reports.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub name: String,
    /// Whether Windows runs it in HDR (its colour space is BT.2020 PQ) rather than SDR.
    pub hdr: bool,
    pub max_nits: f32,
    pub max_full_nits: f32,
    pub min_nits: f32,
}

impl Display {
    pub fn describe(&self) -> String {
        format!(
            "{} {}, up to {} nits ({} full screen, black {:.2})",
            self.name,
            if self.hdr { "in HDR" } else { "in SDR" },
            self.max_nits.round(),
            self.max_full_nits.round(),
            self.min_nits
        )
    }
}

/// The display holding the window `hwnd`.
#[cfg(windows)]
pub fn of_window(hwnd: isize) -> Option<Display> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput6};
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    unsafe {
        let monitor = MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST) as isize;
        if monitor == 0 {
            return None;
        }
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Ok(output) = output.cast::<IDXGIOutput6>() else { continue };
                let Ok(desc) = output.GetDesc1() else { continue };
                if desc.Monitor.0 as isize != monitor {
                    continue;
                }
                let end = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len());
                return Some(Display {
                    name: String::from_utf16_lossy(&desc.DeviceName[..end]),
                    hdr: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                    max_nits: desc.MaxLuminance,
                    max_full_nits: desc.MaxFullFrameLuminance,
                    min_nits: desc.MinLuminance,
                });
            }
        }
        None
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn of_window(_hwnd: isize) -> Option<Display> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    /// Run by hand: every output DXGI knows, as `of_window` would describe it, with its place on the desktop.
    #[test]
    #[ignore]
    fn list_outputs() {
        use windows::core::Interface;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput6};
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                a += 1;
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    o += 1;
                    let Ok(desc) = output.cast::<IDXGIOutput6>().and_then(|o| o.GetDesc1()) else { continue };
                    let end = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len());
                    let r = desc.DesktopCoordinates;
                    println!(
                        "{} at ({}, {}) {}x{}: {}, {} bits, peak {} nits, full screen {}, black {}",
                        String::from_utf16_lossy(&desc.DeviceName[..end]),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        if desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 { "HDR" } else { "SDR" },
                        desc.BitsPerColor,
                        desc.MaxLuminance,
                        desc.MaxFullFrameLuminance,
                        desc.MinLuminance
                    );
                }
            }
        }
    }
}
