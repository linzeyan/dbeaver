use dbstream::{Broker, Outgoing, StartAt, SubscribeSpec};
use driver_nats::NatsBroker;
use std::time::Duration;

fn url() -> String {
    let port = std::env::var("NATS_PORT").unwrap_or_else(|_| "54222".into());
    format!("nats://127.0.0.1:{port}")
}

fn spec(pattern: &str, start: StartAt) -> SubscribeSpec {
    SubscribeSpec {
        pattern: pattern.into(),
        start,
        partition: None,
        qos: None,
    }
}

fn out(topic: &str) -> Outgoing {
    Outgoing {
        topic: topic.into(),
        key: None,
        payload: b"hello".to_vec(),
        headers: vec![("h".into(), b"v".to_vec())],
        qos: None,
        retain: false,
        partition: None,
    }
}

#[tokio::test]
#[ignore = "requires the NATS container (make db-up-nats)"]
async fn a_published_message_arrives_and_its_subject_is_observed() {
    let broker = NatsBroker::connect(&url()).await.expect("connects");
    assert_eq!(broker.server_info().await.unwrap().product, "NATS");
    let mut sub = broker
        .subscribe(spec("t.>", StartAt::Latest))
        .await
        .expect("subscribes");
    broker.publish(out("t.a")).await.expect("publishes");
    let m = tokio::time::timeout(Duration::from_secs(5), sub.messages.recv())
        .await
        .expect("in time")
        .expect("open")
        .expect("not an error");
    assert_eq!(
        (m.topic.as_str(), m.payload.as_slice()),
        ("t.a", &b"hello"[..])
    );
    assert_eq!(m.headers, vec![("h".to_string(), b"v".to_vec())]);
    let topics = broker.topics().await.unwrap();
    assert!(
        topics
            .iter()
            .any(|t| t.name == "t.a" && t.detail.as_deref() == Some("observed"))
    );
}

#[tokio::test]
#[ignore = "requires the NATS container (make db-up-nats)"]
async fn replay_is_refused_for_core_subjects() {
    let broker = NatsBroker::connect(&url()).await.expect("connects");
    let e = broker
        .subscribe(spec("t.>", StartAt::Earliest))
        .await
        .err()
        .expect("refused");
    assert!(e.to_string().contains("JetStream"), "{e}");
}

#[tokio::test]
#[ignore = "requires the NATS container (make db-up-nats)"]
async fn a_jetstream_stream_is_listed() {
    let broker = NatsBroker::connect(&url()).await.expect("connects");
    let name = format!(
        "S{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let port = std::env::var("NATS_PORT").unwrap_or_else(|_| "54222".into());
    let client = async_nats::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    let js = async_nats::jetstream::new(client);
    js.create_stream(async_nats::jetstream::stream::Config {
        name: name.clone(),
        subjects: vec![format!("{name}.>")],
        ..Default::default()
    })
    .await
    .expect("creates the stream");
    let topics = broker.topics().await.unwrap();
    assert!(
        topics
            .iter()
            .any(|t| t.name == name && t.detail.as_deref() == Some("stream"))
    );
}
