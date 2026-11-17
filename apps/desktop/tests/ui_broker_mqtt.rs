//! V3 item 8 (MQTT): subscribe in the pane, publish from the pane, the message appears. L2b-2: a
//! broker's row in the sidebar opens (or focuses) its Broker tab instead of expanding; closing the
//! tab leaves the connection (D7); Disconnect closes the socket — and says goodbye (a DISCONNECT)
//! so the broker does not log a lost client.
mod ui_common;
use slint::ComponentHandle;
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
    // F1: Mosquitto cannot list topics, but the messages that arrived name theirs: the tree is
    // built from them, and the line that says it is empty goes once there is something to show.
    let tree = || -> Vec<String> {
        use slint::Model;
        ui.global::<dbclient_desktop::app::BrokerUi>()
            .get_topics()
            .iter()
            .map(|r| r.label.to_string())
            .collect()
    };
    pump_until_with(&|| format!("the topic tree; {:?}", tree()), || {
        let t = tree();
        t.iter().any(|l| l == "v3") && t.iter().any(|l| l == "mqtt") && t.iter().any(|l| l == "a")
    });
    assert_eq!(
        ui.global::<dbclient_desktop::app::BrokerUi>()
            .get_topics_note(),
        "",
        "the explanation goes once the tree has topics"
    );

    // Closing the broker's tab leaves the connection open: the socket is still there.
    let close = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("Close ") && l.contains("127.0.0.1"))
        .expect("the broker tab's close button");
    click(ui, &close);
    assert!(find(ui, &close).is_none(), "the broker tab should be gone");
    assert!(
        connections_to(51883) >= 1,
        "closing a tab must not close the connection"
    );
    // Its row in the sidebar opens the Broker tab again (a broker has no tree to expand), and a
    // second click focuses that tab instead of opening another.
    assert!(find(ui, "Subscribe").is_none());
    click(ui, "127.0.0.1");
    pump_until("the Broker tab", || find(ui, "Subscribe").is_some());
    click(ui, "127.0.0.1");
    assert_eq!(tab_titles(ui), ["127.0.0.1"], "one Broker tab, focused");
    // Disconnect closes the session, its tab and the socket.
    conn_action(ui, "127.0.0.1", "disconnect");
    assert!(tab_titles(ui).is_empty());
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
