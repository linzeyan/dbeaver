use dbstream::{Broker, BrokerMessage, Outgoing, StartAt, SubscribeSpec, Subscription};
use driver_kafka::KafkaBroker;
use rskafka::client::ClientBuilder;
use std::time::Duration;

fn port() -> String {
    std::env::var("KAFKA_PORT").unwrap_or_else(|_| "59092".into())
}

fn url() -> String {
    format!("kafka://127.0.0.1:{}", port())
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

async fn create_topic(name: &str) {
    let client = ClientBuilder::new(vec![format!("127.0.0.1:{}", port())])
        .build()
        .await
        .expect("connects");
    client
        .controller_client()
        .unwrap()
        .create_topic(name, 2, 1, 5_000)
        .await
        .expect("creates the topic");
    // Creation returns before every broker's metadata has caught up; wait until it is listed.
    for _ in 0..50 {
        if client
            .list_topics()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == name && t.partitions.len() == 2)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("topic {name} never appeared in metadata");
}

fn out(topic: &str, key: &str, payload: String) -> Outgoing {
    Outgoing {
        topic: topic.into(),
        key: Some(key.as_bytes().to_vec()),
        payload: payload.into_bytes(),
        headers: vec![("h".into(), b"v".to_vec())],
        qos: None,
        retain: false,
        partition: None,
    }
}

async fn take(sub: &mut Subscription, n: usize) -> Vec<BrokerMessage> {
    let mut got = Vec::new();
    while got.len() < n {
        match tokio::time::timeout(Duration::from_secs(20), sub.messages.recv()).await {
            Ok(Some(Ok(m))) => got.push(m),
            Ok(Some(Err(e))) => panic!("subscription error: {e}"),
            _ => break,
        }
    }
    got
}

fn spec(topic: &str, start: StartAt) -> SubscribeSpec {
    SubscribeSpec {
        pattern: topic.into(),
        start,
        partition: None,
        qos: None,
    }
}

#[tokio::test]
#[ignore = "requires the Kafka container (make db-up-kafka)"]
async fn ten_keyed_records_replay_from_earliest_with_partitions_and_offsets() {
    let broker = KafkaBroker::connect(&url()).await.expect("connects");
    let topic = unique("replay");
    create_topic(&topic).await;
    let mut sent = Vec::new();
    for i in 0..10 {
        let receipt = broker
            .publish(out(&topic, &format!("key-{i}"), format!("payload-{i}")))
            .await
            .expect("publishes");
        sent.push((receipt.partition.unwrap(), receipt.offset.unwrap(), i));
    }
    let listed = broker.topics().await.unwrap();
    let entry = listed.iter().find(|t| t.name == topic).expect("listed");
    assert_eq!(entry.partitions, Some(2));

    let mut sub = broker
        .subscribe(spec(&topic, StartAt::Earliest))
        .await
        .expect("subscribes");
    let got = take(&mut sub, 10).await;
    assert_eq!(got.len(), 10, "all ten records arrive");
    for (partition, offset, i) in sent {
        let m = got
            .iter()
            .find(|m| m.payload == format!("payload-{i}").as_bytes())
            .expect("payload present");
        assert_eq!((m.partition, m.offset), (Some(partition), Some(offset)));
        assert_eq!(m.key.as_deref(), Some(format!("key-{i}").as_bytes()));
        assert_eq!(m.headers, vec![("h".to_string(), b"v".to_vec())]);
    }
}

#[tokio::test]
#[ignore = "requires the Kafka container (make db-up-kafka)"]
async fn latest_sees_only_what_is_published_afterwards() {
    let broker = KafkaBroker::connect(&url()).await.expect("connects");
    let topic = unique("latest");
    create_topic(&topic).await;
    broker
        .publish(out(&topic, "old", "before".into()))
        .await
        .unwrap();
    let mut sub = broker
        .subscribe(spec(&topic, StartAt::Latest))
        .await
        .expect("subscribes");
    broker
        .publish(out(&topic, "new", "after".into()))
        .await
        .unwrap();
    let got = take(&mut sub, 1).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].payload, b"after");
    // Exactly one: nothing else follows.
    let more = tokio::time::timeout(Duration::from_secs(2), sub.messages.recv()).await;
    assert!(more.is_err(), "no second message: {more:?}");
}
