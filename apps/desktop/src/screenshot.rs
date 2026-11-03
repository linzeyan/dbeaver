//! `--screenshot <out.png>`: renders the main window off-screen with Slint's software
//! renderer and writes a PNG. No native window is created and no display is needed.

use std::cell::Cell;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, PlatformError, Rgb8Pixel};

use crate::Args;
use crate::app;

/// Window size used when `--size` is not given.
pub const DEFAULT_SIZE: (u32, u32) = (1280, 800);

/// Parses `1280x800`.
pub fn parse_size(value: &str) -> Result<(u32, u32), String> {
    let bad = || format!("--size must look like 1280x800, not {value:?}");
    let (w, h) = value.split_once(['x', 'X']).ok_or_else(bad)?;
    let w: u32 = w.parse().map_err(|_| bad())?;
    let h: u32 = h.parse().map_err(|_| bad())?;
    if w == 0 || h == 0 {
        return Err(bad());
    }
    Ok((w, h))
}

/// A platform whose windows are [`MinimalSoftwareWindow`]s that nothing ever shows on
/// screen. It has no event loop: the caller renders by hand.
///
/// Slint asks for one adapter per component, and startup builds more than the main
/// window (the About dialog). Handing every component the same adapter makes the
/// last one built take the window over, so the first request gets `main` and each
/// later one a window of its own.
struct HeadlessPlatform {
    main: Rc<MinimalSoftwareWindow>,
    main_taken: Cell<bool>,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        if self.main_taken.replace(true) {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        } else {
            Ok(self.main.clone())
        }
    }
}

/// Renders the main window as the normal startup builds it and writes `out`.
pub fn run(args: &Args, out: &Path, size: (u32, u32)) -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = size;

    // `NewBuffer`: the buffer below is fresh, so nothing in it can be re-used.
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    // Must precede the first component: the window adapter is requested then.
    slint::platform::set_platform(Box::new(HeadlessPlatform {
        main: window.clone(),
        main_taken: Cell::new(false),
    }))
    .map_err(|e| format!("could not install the headless platform: {e}"))?;

    let started = app::start(args)?;
    // The status bar's catalog count: finished here, not through the event loop.
    app::finish_startup_blocking(&started.ui);

    window.set_size(PhysicalSize::new(width, height));
    started.ui.show()?;
    window.request_redraw();
    slint::platform::update_timers_and_animations();

    let mut pixels = vec![Rgb8Pixel::default(); width as usize * height as usize];
    let drew = window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if !drew {
        return Err("the window reported nothing to draw".into());
    }
    started.ui.hide()?;

    write_png(out, width, height, &pixels)?;
    println!("dbclient screenshot: {} ({width}x{height})", out.display());
    Ok(())
}

fn write_png(
    path: &Path,
    width: u32,
    height: u32,
    pixels: &[Rgb8Pixel],
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let mut bytes = Vec::with_capacity(pixels.len() * 3);
    for p in pixels {
        bytes.extend_from_slice(&[p.r, p.g, p.b]);
    }
    writer.write_image_data(&bytes)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_parses() {
        assert_eq!(parse_size("1280x800"), Ok((1280, 800)));
        assert_eq!(parse_size("640X400"), Ok((640, 400)));
    }

    #[test]
    fn bad_sizes_are_errors() {
        for bad in ["", "1280", "x800", "1280x", "0x800", "axb", "1280x800x2"] {
            assert!(parse_size(bad).is_err(), "{bad:?}");
        }
    }
}
