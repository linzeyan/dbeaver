//! V3 item 7: connection health on PostgreSQL. `docker pause pg-bench`, a ping, the tab dot and the
//! status bar say Down; Reconnect is refused while an edit is staged (naming the count); after
//! `docker unpause` and discarding the edit, Reconnect brings it Up.
mod ui_common;
use slint::Model;
use ui_common::*;

/// Unpauses on every exit path, including a failed assertion.
struct Unpause;
impl Drop for Unpause {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["unpause", "pg-bench"])
            .output();
    }
}

fn psql(sql: &str) -> String {
    docker_exec(
        "pg-bench",
        &["psql", "-U", "bench", "-d", "bench", "-At", "-c", sql],
    )
}

fn dot(ui: &dbclient_desktop::app::AppWindow) -> i32 {
    ui.get_tabs()
        .iter()
        .find(|t| t.active)
        .map(|t| t.status)
        .unwrap()
}

#[test]
#[ignore = "needs the bench PostgreSQL: make db-up (pauses and unpauses pg-bench)"]
fn pause_ping_down_refuse_reconnect_up() {
    let _unpause = Unpause;
    psql("DROP TABLE IF EXISTS public.v3_health");
    psql("CREATE TABLE public.v3_health(id int PRIMARY KEY, label text)");
    psql("INSERT INTO public.v3_health VALUES (1,'one'),(2,'two')");
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(ui, "PostgreSQL", 55432, "bench", "bench", "bench", "public");
    click(ui, "public");
    pump_until("the table", || find(ui, "v3_health").is_some());
    click(ui, "v3_health");
    click(ui, "Content");
    pump_until("the grid", || find(ui, "label row 1").is_some());
    wait_rows(ui, 2);
    assert_eq!(dot(ui), 1, "connected: green dot");
    assert!(ui.get_status_down().is_empty());

    // Stage an edit before the outage.
    edit_cell(ui, 1, "label", "uno");
    assert_eq!(mark(ui, 1, "label"), "edited");

    docker_exec_host(&["pause", "pg-bench"]);
    started.ping_all();
    pump_until_with(
        &|| format!("Down: status {:?} dot {}", ui.get_status_down(), dot(ui)),
        || !ui.get_status_down().is_empty(),
    );
    let sentence = ui.get_status_down().to_string();
    assert!(sentence.contains("connection lost"), "{sentence}");
    assert_eq!(dot(ui), 2, "red dot while down");
    assert!(
        labels(ui).iter().any(|l| l == &sentence),
        "the status bar shows it: {:?}",
        labels(ui)
    );
    eprintln!("down sentence: {sentence}");

    eprintln!("step: refuse");
    // Reconnect is offered but refused while the edit is staged, naming the count.
    click(ui, "Reconnect");
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.contains("Save or discard the 1 staged change before reconnecting")),
        "refusal missing: {:?}",
        labels(ui)
    );
    assert!(
        !ui.get_status_down().is_empty(),
        "still down after the refusal"
    );

    eprintln!("step: unpause");
    docker_exec_host(&["unpause", "pg-bench"]);
    eprintln!("step: discard");
    click(ui, "Discard the changes");
    pump_until("the edit to be discarded", || {
        mark(ui, 1, "label").is_empty()
    });
    eprintln!("step: reconnect");
    click(ui, "Reconnect");
    eprintln!("step: waiting up");
    pump_until_with(
        &|| {
            format!(
                "Up again: status {:?} dot {}",
                ui.get_status_down(),
                dot(ui)
            )
        },
        || ui.get_status_down().is_empty() && dot(ui) == 1,
    );
    // The new connection works: the table is listed again.
    pump_until_with(
        &|| format!("the navigator after reconnect; labels {:?}", labels(ui)),
        || find(ui, "public").is_some(),
    );
    eprintln!(
        "sessions after reconnect: {}",
        psql(
            "SELECT string_agg(state || ':' || left(query, 30), ' | ') FROM pg_stat_activity WHERE datname = 'bench' AND pid <> pg_backend_pid()"
        )
    );
    // Clean up from outside the app: its own connections may hold a lock on the table.
    drop(started);
    let _ = std::process::Command::new("docker")
        .args([
            "exec",
            "pg-bench",
            "psql",
            "-U",
            "bench",
            "-d",
            "bench",
            "-c",
            "SET lock_timeout = '5s'; DROP TABLE IF EXISTS public.v3_health",
        ])
        .output();
}

fn docker_exec_host(args: &[&str]) {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
