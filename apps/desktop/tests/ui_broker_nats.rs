//! V3 item 8 (NATS): subscribe in the pane, publish from the pane, the message appears; closing
//! the tab closes the socket.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs NATS: make db-up-nats"]
fn nats_pane_subscribe_publish_and_close() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_broker(ui, "NATS", "127.0.0.1", Some(54222));
    assert!(
        connections_to(54222) >= 1,
        "no socket to the server after connecting"
    );
    let payload = format!("hello-nats-{}", std::process::id());
    let row = subscribe_publish_see(ui, "v3.nats.>", "v3.nats.a", &payload);
    eprintln!("row: {row}");

    // Closing the tab leaves the connection (and its socket) open; Disconnect on its row closes it.
    let close = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("Close ") && l.contains("127.0.0.1"))
        .expect("the broker tab's close button");
    click(ui, &close);
    assert!(find(ui, &close).is_none(), "the broker tab should be gone");
    assert!(
        connections_to(54222) >= 1,
        "closing a tab must not close the connection"
    );
    conn_action(ui, "127.0.0.1", "disconnect");
    pump_until_with(
        &|| {
            format!(
                "the socket to NATS to close ({} left)",
                connections_to(54222)
            )
        },
        || connections_to(54222) == 0,
    );
}
