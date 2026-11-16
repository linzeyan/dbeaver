//! `--screenshot <out.png>`: renders the main window off-screen with Slint's software
//! renderer and writes a PNG. No native window is created and no display is needed.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
use slint::{ComponentHandle, EventLoopError, PhysicalSize, PlatformError, Rgb8Pixel};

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

/// Work posted with `slint::invoke_from_event_loop`, run by [`pump`]. Async results (a connect, a
/// page of rows) land through it, so a scenario that waits for them has to drain it.
struct Queue {
    events: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
}

static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();

fn queue() -> &'static Arc<Queue> {
    QUEUE.get_or_init(|| {
        Arc::new(Queue {
            events: Mutex::new(VecDeque::new()),
        })
    })
}

struct Proxy(Arc<Queue>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        self.0.events.lock().unwrap().push_back(event);
        Ok(())
    }
}

/// Runs what async tasks posted so far, then Slint's timers. The headless stand-in for one turn of
/// the event loop; only the scenario driver calls it.
pub fn pump() {
    loop {
        let next = queue().events.lock().unwrap().pop_front();
        match next {
            Some(event) => event(),
            None => break,
        }
    }
    slint::platform::update_timers_and_animations();
    // Layout is what makes the grid report its viewport, which is what asks for the next page
    // (and turns "12+ rows" into "12 rows"). A real window lays out every frame, so draw one.
    SCRATCH.with(|scratch| {
        if let Some((window, size, buffer)) = scratch.borrow_mut().as_mut() {
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(buffer, size.0 as usize);
            });
        }
    });
}

type Scratch = (Rc<MinimalSoftwareWindow>, (u32, u32), Vec<Rgb8Pixel>);

thread_local! {
    /// The window to draw (into a throw-away buffer) on every [`pump`] while a scenario runs.
    static SCRATCH: RefCell<Option<Scratch>> = const { RefCell::new(None) };
}

/// Every window adapter handed out, in creation order: the main window, About, then (once it is
/// opened) Settings.
type Windows = Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>;

/// A platform whose windows are [`MinimalSoftwareWindow`]s that nothing ever shows on
/// screen. It has no event loop: the caller renders by hand.
///
/// Slint asks for one adapter per component, and startup builds more than the main
/// window (the About dialog). Handing every component the same adapter makes the
/// last one built take the window over, so the first request gets `main` and each
/// later one a window of its own.
struct HeadlessPlatform {
    main: Rc<MinimalSoftwareWindow>,
    made: Windows,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = if self.made.borrow().is_empty() {
            self.main.clone()
        } else {
            MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)
        };
        self.made.borrow_mut().push(window.clone());
        Ok(window)
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(queue().clone())))
    }
}

/// Draws `window` at `size` once.
fn draw(
    window: &MinimalSoftwareWindow,
    size: (u32, u32),
) -> Result<Vec<Rgb8Pixel>, Box<dyn std::error::Error>> {
    let (width, height) = size;
    window.set_size(PhysicalSize::new(width, height));
    window.request_redraw();
    slint::platform::update_timers_and_animations();
    let mut pixels = vec![Rgb8Pixel::default(); width as usize * height as usize];
    let drew = window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    });
    if !drew {
        return Err("the window reported nothing to draw".into());
    }
    Ok(pixels)
}

/// Renders the main window as the normal startup builds it (or in a scenario's state) and writes `out`.
pub fn run(args: &Args, out: &Path, size: (u32, u32)) -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = size;
    let scenario_dir = match &args.scenario {
        Some(name) => {
            if let Some(why) = crate::scenarios::skip_reason(name) {
                println!("dbclient scenario {name}: skipped, {why}");
                return Ok(());
            }
            Some(crate::scenarios::prepare(Some(name))?)
        }
        None => None,
    };

    // `NewBuffer`: the buffer below is fresh, so nothing in it can be re-used.
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let made: Windows = Rc::default();
    // Must precede the first component: the window adapter is requested then.
    slint::platform::set_platform(Box::new(HeadlessPlatform {
        main: window.clone(),
        made: made.clone(),
    }))
    .map_err(|e| format!("could not install the headless platform: {e}"))?;

    let started = match &scenario_dir {
        Some(dir) => app::start_with_vault(args, Box::new(crate::scenarios::MemVault::default()))
            .inspect_err(|_| crate::scenarios::cleanup(&dir.dir))?,
        None => app::start(args)?,
    };
    // The status bar's catalog count: finished here, not through the event loop.
    app::finish_startup_blocking(&started.ui);

    window.set_size(PhysicalSize::new(width, height));
    started.ui.show()?;
    if scenario_dir.is_some() {
        SCRATCH.with(|s| {
            *s.borrow_mut() = Some((
                window.clone(),
                size,
                vec![Rgb8Pixel::default(); width as usize * height as usize],
            ));
        });
    }

    // Which window the scenario wants drawn, and at what size.
    let mut target: (Rc<MinimalSoftwareWindow>, (u32, u32)) = (window.clone(), size);
    if let (Some(name), Some(dir)) = (&args.scenario, &scenario_dir) {
        let driven = crate::scenarios::drive(&started, name, dir, args.dark.unwrap_or(false));
        if let Err(e) = driven {
            crate::scenarios::cleanup(&dir.dir);
            return Err(format!("scenario {name}: {e}").into());
        }
        // Settle animations and the last posted work before the one render.
        for _ in 0..10 {
            pump();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        println!(
            "dbclient scenario {name}: {}",
            crate::scenarios::describe(&started.ui)
        );
        SCRATCH.with(|s| *s.borrow_mut() = None);
        let made = made.borrow();
        if name == "about" {
            // Created second, at startup.
            target = (made[1].clone(), args.size.unwrap_or((400, 340)));
        } else if name.starts_with("settings-") {
            let last = made.last().ok_or("no Settings window was built")?;
            target = (last.clone(), args.size.unwrap_or((700, 460)));
        }
    }

    let pixels = draw(&target.0, target.1)?;
    let (width, height) = target.1;
    started.ui.hide()?;
    if let Some(dir) = &scenario_dir {
        crate::scenarios::cleanup(&dir.dir);
    }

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
