use dbstream::{Broker, Outgoing, StartAt, SubscribeSpec};
use driver_mqtt::MqttBroker;
use std::time::Duration;

fn url() -> String {
    let port = std::env::var("MQTT_PORT").unwrap_or_else(|_| "51883".into());
    format!("mqtt://127.0.0.1:{port}")
}

#[tokio::test]
#[ignore = "requires the MQTT container (make db-up-mqtt)"]
async fn a_published_message_arrives_and_its_topic_is_observed() {
    let broker = MqttBroker::connect(&url()).await.expect("connects");
    let mut sub = broker
        .subscribe(SubscribeSpec {
            pattern: "t/#".into(),
            start: StartAt::Latest,
            partition: None,
            qos: Some(0),
        })
        .await
        .expect("subscribes");
    // SUBACK is not awaited by the client; publish until the first one lands.
    let mut got = None;
    for _ in 0..10 {
        broker
            .publish(Outgoing {
                topic: "t/a".into(),
                key: None,
                payload: b"hello".to_vec(),
                headers: vec![],
                qos: Some(0),
                retain: false,
                partition: None,
            })
            .await
            .expect("publishes");
        if let Ok(Some(m)) =
            tokio::time::timeout(Duration::from_millis(500), sub.messages.recv()).await
        {
            got = Some(m.expect("a message, not an error"));
            break;
        }
    }
    let message = got.expect("a message within 5 s");
    assert_eq!(message.topic, "t/a");
    assert_eq!(message.payload, b"hello");
    let topics = broker.topics().await.unwrap();
    assert!(topics.iter().any(|t| t.name == "t/a"), "{topics:?}");
    assert!(!broker.capabilities().lists_topics);
    sub.stop();
    broker.close().await.unwrap();
}
