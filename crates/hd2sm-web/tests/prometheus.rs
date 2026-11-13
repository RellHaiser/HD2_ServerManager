//! The Prometheus figures over the stand-in backend (Phase 6g): servers by URL name, the counters fed by
//! events, the store's gauges, and never a player's name or address.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{PLAYER_IP, Rig};
use hd2sm_core::model::DesiredState;
use hd2sm_core::public::PublicAction;
use hd2sm_query::ServerStatus;
use hd2sm_store::Outcome;
use hd2sm_supervisor::{Event, EventKind, RestartReason, ServerState};
use hd2sm_web::prometheus::{Counters, Exporter};

#[tokio::test(flavor = "multi_thread")]
async fn the_figures_name_servers_never_players() {
    let rig = Rig::relaxed().await;
    rig.add_profile(rig.alpha, "Main").await;
    rig.store()
        .set_desired(rig.alpha, DesiredState::Running)
        .await
        .unwrap();
    rig.fake.with_snapshot(rig.alpha, |s| {
        s.status = Some(ServerStatus {
            map: "Alps3".into(),
            num_players: 1,
            max_players: 16,
            ..ServerStatus::default()
        });
        s.rtt = Some(Duration::from_millis(12));
    });
    rig.fake
        .with_snapshot(rig.bravo, |s| s.state = ServerState::Crashed);
    rig.store()
        .record_public_action(
            rig.alpha,
            PublicAction::NextMap,
            "hash".into(),
            Outcome::Refused("players"),
            String::new(),
            rig.now(),
        )
        .await
        .unwrap();
    rig.ban(hd2sm_core::bans::BanScope::Global).await;

    let counters = Arc::new(Counters::default());
    for kind in [
        EventKind::Restarting {
            reason: RestartReason::Crashed,
            delay: Duration::ZERO,
        },
        EventKind::Restarting {
            reason: RestartReason::Crashed,
            delay: Duration::ZERO,
        },
        EventKind::ProcessExited {
            code: Some(3),
            expected: false,
        },
        EventKind::ProcessExited {
            code: Some(0),
            expected: true,
        },
    ] {
        counters.observe(&Event {
            server: rig.bravo,
            at: rig.now(),
            kind,
        });
    }
    let exporter = Exporter::new(rig.fake.clone(), None, counters);
    let text = exporter.text().await.unwrap();
    for expected in [
        r#"hd2sm_server_state{server="alpha",state="running"} 1"#,
        r#"hd2sm_server_state{server="bravo",state="crashed"} 1"#,
        r#"hd2sm_server_desired_running{server="alpha"} 1"#,
        r#"hd2sm_server_desired_running{server="bravo"} 0"#,
        r#"hd2sm_server_players{server="alpha"} 1"#,
        r#"hd2sm_server_max_players{server="alpha"} 16"#,
        r#"hd2sm_server_query_seconds{server="alpha"} 0.012"#,
        r#"hd2sm_server_cpu_percent{server="alpha"} 12.5"#,
        r#"hd2sm_server_restarts_total{server="bravo",reason="crashed"} 2"#,
        r#"hd2sm_server_crashes_total{server="bravo"} 1"#,
        r#"hd2sm_public_actions_24h{server="alpha",action="next_map",outcome="refused:players"} 1"#,
        "hd2sm_bans_active 1",
        "hd2sm_ban_hits_total 0",
        "hd2sm_build_info{version=",
    ] {
        assert!(text.contains(expected), "{expected} in:\n{text}");
    }
    // The player table holds a name and an address: neither is exported.
    assert!(!text.contains("Player1"));
    assert!(!text.contains(&PLAYER_IP.to_string()));
}
