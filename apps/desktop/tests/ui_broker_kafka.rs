//! V3 item 8 (Kafka): publish from the pane (to a topic made with kafka-topics.sh), subscribe from the
//! earliest offset, the record appears; closing the tab closes the sockets.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs Kafka: make db-up-kafka"]
fn kafka_pane_publish_subscribe_and_close() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_broker(ui, "Kafka", "127.0.0.1:59092", None);
    assert!(
        connections_to(59092) >= 1,
        "no socket to the broker after connecting"
    );
    let topic = format!("v3-topic-{}", std::process::id());
    let payload = format!("hello-kafka-{}", std::process::id());

    // The pane publishes only to a topic that exists (it says "there is no Kafka topic named …"
    // otherwise, by design): create one with the broker's own tool.
    docker_exec(
        "kafka-test",
        &[
            "/opt/kafka/bin/kafka-topics.sh",
            "--bootstrap-server",
            "127.0.0.1:59092",
            "--create",
            "--topic",
            &topic,
        ],
    );
    pointer_click(ui, &get(ui, "Publish panel"));
    type_into(ui, "Publish topic", &topic);
    type_into(ui, "Publish payload", &payload);
    click(ui, "Publish");
    pump_until_with(
        &|| format!("the publish receipt; labels {:?}", labels(ui)),
        || labels(ui).iter().any(|l| l.starts_with("Published to ")),
    );
    eprintln!(
        "{:?}",
        labels(ui)
            .into_iter()
            .find(|l| l.starts_with("Published to "))
    );

    // Subscribe from the earliest offset: the record is there.
    choose(ui, "Start at", "Earliest");
    type_into(ui, "Subscribe pattern", &topic);
    click(ui, "Subscribe");
    pump_until_with(
        &|| format!("the record {payload:?}; labels {:?}", labels(ui)),
        || {
            labels(ui)
                .iter()
                .any(|l| l.contains(&payload) && l.starts_with(&topic))
        },
    );

    // Closing the tab leaves the connection (and its socket) open; Disconnect on its row closes it.
    let close = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("Close ") && l.contains("127.0.0.1"))
        .expect("the broker tab's close button");
    click(ui, &close);
    assert!(find(ui, &close).is_none(), "the broker tab should be gone");
    assert!(
        connections_to(59092) >= 1,
        "closing a tab must not close the connection"
    );
    conn_action(ui, "127.0.0.1:59092", "disconnect");
    pump_until_with(
        &|| {
            format!(
                "every socket to Kafka to close ({} left)",
                connections_to(59092)
            )
        },
        || connections_to(59092) == 0,
    );
}
