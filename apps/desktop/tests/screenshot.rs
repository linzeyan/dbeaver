//! Runs the real binary in `--screenshot` mode. A separate process per case is also
//! what the feature needs: Slint's platform can be installed once per process.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

fn shoot(name: &str, extra: &[&str]) -> (png::OutputInfo, Vec<u8>, PathBuf) {
    let out = std::env::temp_dir().join(format!("dbclient-shot-{}-{name}.png", std::process::id()));
    let _ = std::fs::remove_file(&out);
    let result = Command::new(env!("CARGO_BIN_EXE_dbclient"))
        .arg("--screenshot")
        .arg(&out)
        .args(extra)
        .output()
        .expect("run dbclient");
    assert!(
        result.status.success(),
        "dbclient failed: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let decoder = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(&out).expect("output file exists"),
    ));
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buf).expect("valid PNG data");
    buf.truncate(info.buffer_size());
    (info, buf, out)
}

fn distinct_colours(info: &png::OutputInfo, data: &[u8]) -> usize {
    let channels = info.color_type.samples();
    data.chunks(channels).collect::<HashSet<_>>().len()
}

#[test]
fn renders_a_png_of_the_requested_size_that_is_not_one_colour() {
    let (info, data, out) = shoot("size", &["--size", "800x500"]);
    assert_eq!((info.width, info.height), (800, 500));
    assert!(
        distinct_colours(&info, &data) > 1,
        "the screenshot is a single solid colour: nothing was drawn"
    );
    let _ = std::fs::remove_file(out);
}

#[test]
fn default_size_and_both_appearances_differ() {
    let (light_info, light, a) = shoot("light", &["--appearance", "light"]);
    let (dark_info, dark, b) = shoot("dark", &["--appearance", "dark"]);
    assert_eq!((light_info.width, light_info.height), (1280, 800));
    assert_eq!((dark_info.width, dark_info.height), (1280, 800));
    assert!(distinct_colours(&light_info, &light) > 1);
    assert!(distinct_colours(&dark_info, &dark) > 1);
    assert_ne!(light, dark, "--appearance had no effect on the render");
    let _ = std::fs::remove_file(a);
    let _ = std::fs::remove_file(b);
}
