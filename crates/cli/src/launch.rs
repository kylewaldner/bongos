//! Reaching the running instance from the command line, or starting it.

use std::io;
use std::os::unix::net::UnixDatagram;

use anyhow::{Result, bail};
use bongos_server_model::instance::CONNECT_RETRY;
use bongos_server_model::{CONNECT_DEADLINE, Clock, InstanceLocation, Presence, probe};

/// Hands `ipc_url` (the address of the client's handshake server) to the instance at `location`.
///
/// With no usable location, or no instance there, `spawn` starts the app detached; it is given the
/// same address on its command line. An instance that holds its lock but has not bound its socket
/// yet (it is booting) is waited for until [`CONNECT_DEADLINE`] on `clock`, never started a second
/// time.
pub fn launch_or_connect(
    location: Option<&InstanceLocation>,
    ipc_url: &str,
    clock: &dyn Clock,
    spawn: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let Some(location) = location else {
        return spawn();
    };
    let deadline = clock.now() + CONNECT_DEADLINE;
    loop {
        let error = match send_to_instance(location, ipc_url) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if !matches!(probe(location), Ok(Presence::Running)) {
            return spawn();
        }
        if clock.now() >= deadline {
            bail!(
                "another bongos holds {} but {} did not answer within {} s: {error}",
                location.lock.display(),
                location.socket.display(),
                CONNECT_DEADLINE.as_secs()
            );
        }
        clock.pause(CONNECT_RETRY);
    }
}

fn send_to_instance(location: &InstanceLocation, message: &str) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.connect(&location.socket)?;
    socket.send(message.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_server_model::{Claim, RealClock, claim};
    use std::cell::Cell;

    fn location(root: &std::path::Path) -> InstanceLocation {
        let dir = root.join("run");
        InstanceLocation {
            socket: dir.join("bongos-test.sock"),
            lock: dir.join("bongos-test.lock"),
            dir,
            data_dir: None,
        }
    }

    #[test]
    fn a_running_instance_gets_the_address_and_nothing_is_spawned() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let Claim::Primary(guard) = claim(&location, &RealClock::new()).unwrap() else {
            panic!("expected the primary");
        };
        let spawned = Cell::new(false);
        launch_or_connect(
            Some(&location),
            "bongos-cli://test",
            &RealClock::new(),
            || {
                spawned.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(!spawned.get());
        let mut buf = [0u8; 64];
        let len = guard.socket().recv(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"bongos-cli://test");
    }

    #[test]
    fn no_instance_spawns_the_app_once() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let spawned = Cell::new(0);
        launch_or_connect(
            Some(&location),
            "bongos-cli://test",
            &RealClock::new(),
            || {
                spawned.set(spawned.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(spawned.get(), 1);

        let spawned = Cell::new(0);
        launch_or_connect(None, "bongos-cli://test", &RealClock::new(), || {
            spawned.set(spawned.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(spawned.get(), 1);
    }
}
