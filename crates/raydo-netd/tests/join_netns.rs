use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use raydo_netd::client::Client;
use raydo_netd::proto::ErrorCode;

fn netns_inode(pid: u32) -> Option<String> {
    let target = std::fs::read_link(format!("/proc/{pid}/ns/net")).ok()?;
    let target = target.to_string_lossy().into_owned();
    let start = target.find('[')? + 1;
    let end = target.rfind(']')?;
    Some(target[start..end].to_string())
}

fn run() -> Result<(), String> {
    let state = std::env::temp_dir().join(format!("raydo-netd-join-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    std::env::set_var("RAYDO_NETD_STATE", &state);
    std::env::set_var("RAYDO_NETD_BIN", env!("CARGO_BIN_EXE_raydo-netd"));
    let mut client = Client::ensure_up().map_err(|e| format!("ensure_up: {e:?}"))?;
    let outcome = (|| -> Result<(), String> {
        let (primary, _, token) = client
            .spawn_stdio_with_token(
                "primary",
                vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                &[],
                None,
                None,
            )
            .map_err(|e| format!("spawn primary: {e:?}"))?;
        let primary_pid = primary.pid.ok_or("primary has no pid")? as u32;
        let (other, _, other_token) = client
            .spawn_stdio_with_token(
                "other",
                vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                &[],
                None,
                None,
            )
            .map_err(|e| format!("spawn other: {e:?}"))?;
        let other_pid = other.pid.ok_or("other has no pid")? as u32;
        let cross = client
            .spawn_join_stdio(
                "primary#cross",
                "primary",
                &other_token,
                vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                &[],
                None,
                None,
            )
            .expect_err("another session's valid token must fail");
        if cross.code != ErrorCode::Unauthorized {
            return Err(format!(
                "cross-session token returned {:?}, expected Unauthorized",
                cross.code
            ));
        }
        let wrong = client
            .spawn_join_stdio(
                "primary#wrong",
                "primary",
                "wrong-token",
                vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                &[],
                None,
                None,
            )
            .expect_err("wrong token must fail");
        if wrong.code != ErrorCode::Unauthorized {
            return Err(format!("wrong token returned {:?}, expected Unauthorized", wrong.code));
        }
        let (joined, _) = client
            .spawn_join_stdio(
                "primary#child",
                "primary",
                &token,
                vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                &[],
                None,
                None,
            )
            .map_err(|e| format!("join primary: {e:?}"))?;
        let joined_pid = joined.pid.ok_or("joined session has no pid")? as u32;
        if joined_pid == primary_pid {
            return Err("joined session reused the primary pid".into());
        }
        let primary_net =
            netns_inode(primary_pid).ok_or("cannot read primary netns inode")?;
        let other_net = netns_inode(other_pid).ok_or("cannot read other netns inode")?;
        let self_net = netns_inode(std::process::id()).ok_or("cannot read self netns inode")?;
        if primary_net == self_net {
            return Err("primary did not get its own network namespace".into());
        }
        if primary_net == other_net {
            return Err("other session reused primary network namespace".into());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if netns_inode(joined_pid).as_deref() == Some(primary_net.as_str()) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "joined netns {:?} != primary netns {primary_net}",
                    netns_inode(joined_pid)
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    })();
    let _ = client.detach("primary#child");
    let _ = client.detach("other");
    let _ = client.detach("primary");
    let _ = client.shutdown();
    let _ = std::fs::remove_dir_all(&state);
    outcome
}

#[test]
fn joined_secondary_shares_primary_network_namespace() {
    if let Err(message) = run() {
        panic!("{message}");
    }
}
