//! Against a real server: `make db-up-etcd`, then `make test-etcd`.
//!
//! Seeded through `dbhttp` (and the keys are cleaned up the same way), so the fixture does not
//! depend on the code under test. Each test works under a prefix of its own, because the tests
//! of one binary run at once against one server.

use arrow::array::{Array, AsArray, RecordBatch};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use dbconn::{Browse, Driver, EditedCell, RowDelete, RowEdits, RowInsert, RowUpdate};
use dbhttp::{Auth, HttpClient};
use driver_etcd::EtcdSource;
use http::Method;
use serde_json::{Value, json};
use std::time::Duration;

const URL: &str = "etcd://127.0.0.1:52379";

fn http() -> HttpClient {
    HttpClient::new(
        url::Url::parse("http://127.0.0.1:52379/").unwrap(),
        Auth::None,
        Duration::from_secs(60),
    )
    .unwrap()
}

async fn post(path: &str, body: Value) -> Value {
    http()
        .json(Method::POST, path, Some(&body))
        .await
        .unwrap_or_else(|e| panic!("{path}: {e} (run `make db-up-etcd`)"))
}

fn b(text: &str) -> String {
    B64.encode(text)
}

async fn put(key: &str, value: &str) {
    post("/v3/kv/put", json!({"key": b(key), "value": b(value)})).await;
}

async fn clear_prefix(prefix: &str) {
    let mut end = prefix.as_bytes().to_vec();
    *end.last_mut().unwrap() += 1;
    post(
        "/v3/kv/deleterange",
        json!({"key": b(prefix), "range_end": B64.encode(end)}),
    )
    .await;
}

async fn get(key: &str) -> Option<String> {
    let r = post("/v3/kv/range", json!({"key": b(key)})).await;
    let value = r.pointer("/kvs/0/value").and_then(Value::as_str)?;
    Some(String::from_utf8(B64.decode(value).unwrap()).unwrap())
}

async fn source() -> EtcdSource {
    EtcdSource::connect(URL)
        .await
        .expect("the etcd container is not reachable; run `make db-up-etcd`")
}

fn strings(batch: &RecordBatch, column: &str) -> Vec<String> {
    let array = batch.column_by_name(column).unwrap().as_string::<i32>();
    (0..array.len())
        .map(|i| array.value(i).to_string())
        .collect()
}

fn cell(column: &str, value: &str) -> EditedCell {
    EditedCell {
        column: column.into(),
        value: Some(value.into()),
    }
}

#[tokio::test]
#[ignore = "requires the etcd container (make db-up-etcd)"]
async fn relations_cursor_and_browse() {
    // 1,200 keys under two prefixes, plus one in root.
    clear_prefix("/it-a/").await;
    clear_prefix("it-b/").await;
    for i in 0..700 {
        put(&format!("/it-a/k{i:04}"), &format!("v{i}")).await;
    }
    for i in 0..500 {
        put(&format!("it-b/k{i:04}"), &format!("w{i}")).await;
    }
    let db = source().await;
    assert_eq!(db.server_info().await.unwrap().product, "etcd");

    let names: Vec<String> = db
        .relations("keys")
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert!(names.contains(&"/it-a/".to_string()), "{names:?}");
    assert!(names.contains(&"it-b/".to_string()), "{names:?}");

    // A cursor of batch 500 over the whole 700: two pages. Over a group of 1,200 keys' worth,
    // use a prefix that spans both groups' neighbours: `get "" --prefix` is too wide to count,
    // so check exact paging on a 1,200-key range built from both groups.
    let mut cursor = db.cursor(r#"get "/it-a/" --prefix"#, 500).await.unwrap();
    let mut pages = Vec::new();
    while let Some(batch) = cursor.fetch().await.unwrap() {
        pages.push(strings(&batch, "key"));
    }
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [500, 200]);
    let all: Vec<String> = pages.concat();
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(all, sorted, "in key order, no duplicates");

    // 1,200 keys in one range, three pages of 500, 500, 200.
    clear_prefix("it-c/").await;
    for i in 0..1200 {
        put(&format!("it-c/k{i:04}"), "x").await;
    }
    let mut cursor = db.cursor(r#"get "it-c/" --prefix"#, 500).await.unwrap();
    let mut sizes = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut wrote_midway = false;
    while let Some(batch) = cursor.fetch().await.unwrap() {
        sizes.push(batch.num_rows());
        keys.extend(strings(&batch, "key"));
        if !wrote_midway {
            // A write landing between pages changes neither of them: the cursor is pinned to a revision.
            put("it-c/k0000-late", "new").await;
            put("it-c/zzz", "new").await;
            wrote_midway = true;
        }
    }
    assert_eq!(sizes, [500, 500, 200], "three pages");
    assert_eq!(keys.len(), 1200);
    let mut expected = keys.clone();
    expected.sort();
    expected.dedup();
    assert_eq!(
        keys, expected,
        "key order, no duplicates, none of the late writes"
    );
    assert!(
        !keys
            .iter()
            .any(|k| k.contains("late") || k.ends_with("zzz"))
    );

    // Browse with a filter inside the group.
    let statement = db.browse(&Browse {
        schema: "keys",
        relation: "it-c/",
        filter: Some("k00"),
        order: None,
        keys: &["key".to_string()],
        limit: None,
        offset: None,
    });
    let mut stream = db.query(&statement, 1000).await.unwrap();
    let batch = stream.next_batch().await.unwrap().unwrap();
    assert!(
        strings(&batch, "key")
            .iter()
            .all(|k| k.starts_with("it-c/k00"))
    );
    drop(stream);

    // The six columns, with real revisions.
    let mut stream = db
        .query(r#"get "it-a/" --prefix --limit 1"#, 10)
        .await
        .unwrap();
    assert!(
        stream.next_batch().await.unwrap().is_none(),
        "no such keys: nothing"
    );
    let mut stream = db.query(r#"get "/it-a/k0001""#, 10).await.unwrap();
    let batch = stream.next_batch().await.unwrap().unwrap();
    assert_eq!(strings(&batch, "value"), ["v1"]);
    assert!(
        batch
            .column_by_name("mod_revision")
            .unwrap()
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0)
            > 0
    );
    drop(stream);

    for p in ["/it-a/", "it-b/", "it-c/"] {
        clear_prefix(p).await;
    }
}

#[tokio::test]
#[ignore = "requires the etcd container (make db-up-etcd)"]
async fn write_rows_round_trip() {
    clear_prefix("it-w/").await;
    let db = source().await;
    put("it-w/one", "1").await;
    put("it-w/gone", "x").await;

    let edits = RowEdits {
        schema: "keys".into(),
        relation: "it-w/".into(),
        updates: vec![RowUpdate {
            key: vec![cell("key", "it-w/one")],
            set: vec![cell("value", "one \"edited\"\nline")],
        }],
        inserts: vec![RowInsert {
            set: vec![cell("key", "it-w/two words"), cell("value", "2")],
        }],
        deletes: vec![RowDelete {
            key: vec![cell("key", "it-w/gone")],
        }],
    };
    let statements = db.write_rows(&edits).await.unwrap();
    assert_eq!(statements.len(), 3);
    for statement in &statements {
        let mut result = db.query(statement, 10).await.unwrap();
        while result.next_batch().await.unwrap().is_some() {}
    }
    assert_eq!(
        get("it-w/one").await.as_deref(),
        Some("one \"edited\"\nline")
    );
    assert_eq!(get("it-w/two words").await.as_deref(), Some("2"));
    assert_eq!(get("it-w/gone").await, None);

    // Other columns are refused before anything is sent.
    let refused = RowEdits {
        schema: "keys".into(),
        relation: "it-w/".into(),
        updates: vec![RowUpdate {
            key: vec![cell("key", "it-w/one")],
            set: vec![cell("lease", "7")],
        }],
        inserts: vec![],
        deletes: vec![],
    };
    assert!(db.write_rows(&refused).await.is_err());

    // `del --prefix` and a statement that fails in the middle of a multi-line one.
    let mut gone = db.query(r#"del "it-w/" --prefix"#, 10).await.unwrap();
    let batch = gone.next_batch().await.unwrap().unwrap();
    assert_eq!(
        batch
            .column_by_name("deleted")
            .unwrap()
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );
    let err = db.query("put it-w/a 1\nwibble x", 10).await.err().unwrap();
    assert_eq!(err.statement_position(), Some(14));
    let err = db.query("watch it-w/ --prefix", 10).await.err().unwrap();
    assert!(err.to_string().contains("use Watch in the Content tab"));
    clear_prefix("it-w/").await;
}

#[tokio::test]
#[ignore = "requires the etcd container (make db-up-etcd)"]
async fn binary_values_are_shown_as_hex_and_marked() {
    clear_prefix("it-bin/").await;
    post(
        "/v3/kv/put",
        json!({"key": b("it-bin/k"), "value": B64.encode([0xFFu8, 0x00, 0x10])}),
    )
    .await;
    let db = source().await;
    let mut stream = db.query(r#"get "it-bin/k""#, 10).await.unwrap();
    let schema = stream.schema();
    let batch = stream.next_batch().await.unwrap().unwrap();
    assert_eq!(strings(&batch, "value"), ["0xff0010"]);
    assert_eq!(
        schema
            .field_with_name("value")
            .unwrap()
            .metadata()
            .get(driver_etcd::BYTES_AS_HEX)
            .map(String::as_str),
        Some("true")
    );
    drop(stream);
    clear_prefix("it-bin/").await;
}

#[tokio::test]
#[ignore = "requires the etcd container (make db-up-etcd)"]
async fn watch_sees_a_put_and_a_delete() {
    clear_prefix("it-watch/").await;
    let db = source().await;
    let mut subscription = db.watch(b"it-watch/", true, None).await.unwrap();

    put("it-watch/k", "hello").await;
    post("/v3/kv/deleterange", json!({"key": b("it-watch/k")})).await;

    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while seen.len() < 2 {
        let message = tokio::time::timeout_at(deadline, subscription.messages.recv())
            .await
            .expect("no event within 5 s")
            .expect("the watch ended")
            .expect("the watch failed");
        let kind = String::from_utf8(message.headers[0].1.clone()).unwrap();
        seen.push((kind, message.topic, message.payload, message.offset));
    }
    assert_eq!(
        (seen[0].0.as_str(), seen[0].1.as_str(), seen[0].2.as_slice()),
        ("PUT", "it-watch/k", &b"hello"[..])
    );
    assert_eq!(seen[1].0, "DELETE");
    assert!(
        seen[1].3 > seen[0].3 && seen[0].3.unwrap() > 0,
        "offsets are mod revisions: {seen:?}"
    );

    // Replay from a revision: the PUT is still there to read.
    let mut replay = db.watch(b"it-watch/k", false, seen[0].3).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), replay.messages.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.payload, b"hello");
    replay.stop();
    subscription.stop();
}
