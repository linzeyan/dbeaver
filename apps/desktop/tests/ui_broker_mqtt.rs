//! V3 item 8 (MQTT): subscribe in the pane, publish from the pane, the message appears; closing the
//! tab closes the socket — and says goodbye (a DISCONNECT) so the broker does not log a lost client.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs Mosquitto: make db-up-mqtt"]
fn mqtt_pane_subscribe_publish_and_close() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_broker(ui, "MQTT", "127.0.0.1", Some(51883));
    assert!(
        connections_to(51883) >= 1,
        "no socket to the broker after connecting"
    );
    let payload = format!("hello-v3-{}", std::process::id());
    let row = subscribe_publish_see(ui, "v3/mqtt/#", "v3/mqtt/a", &payload);
    eprintln!("row: {row}");

    // The last tab cannot be closed: open another, then close the broker's.
    click(ui, "New connection tab");
    let close = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("Close ") && l.contains("127.0.0.1"))
        .expect("the broker tab's close button");
    click(ui, &close);
    assert!(find(ui, &close).is_none(), "the broker tab should be gone");
    pump_until("the socket to the broker to close", || {
        connections_to(51883) == 0
    });
    // The broker's own log: a clean DISCONNECT is logged as "disconnected", a vanished socket as
    // "closed its connection".
    std::thread::sleep(std::time::Duration::from_millis(500));
    let log = std::process::Command::new("docker")
        .args(["logs", "--tail", "15", "mqtt-test"])
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&log.stdout),
        String::from_utf8_lossy(&log.stderr)
    );
    eprintln!("{log}");
    // Mosquitto 2.1: a DISCONNECT packet logs "… disconnected." with no reason (mosquitto_pub does
    // exactly that); a socket that just went away logs "… disconnected: connection closed by client."
    let last = log
        .lines()
        .rev()
        .find(|l| l.contains("disconnected"))
        .unwrap_or("");
    assert!(
        last.trim_end().ends_with("disconnected."),
        "the broker saw a dropped socket, not a DISCONNECT: {last:?}"
    );
}
