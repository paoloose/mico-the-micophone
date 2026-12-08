//! Who uses the device, to count the apps recording Mico Mic (the daemon's own I/O aside).

use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
pub struct Clients {
    /// Client id → process id, from AddDeviceClient.
    known: BTreeMap<u32, i32>,
    /// Clients with I/O running (StartIO without StopIO yet).
    running: BTreeMap<u32, u32>,
    owner: Option<i32>,
}

impl Clients {
    pub fn add(&mut self, client: u32, pid: i32) {
        self.known.insert(client, pid);
    }

    pub fn remove(&mut self, client: u32) {
        self.known.remove(&client);
        self.running.remove(&client);
    }

    pub fn start(&mut self, client: u32) {
        *self.running.entry(client).or_default() += 1;
    }

    pub fn stop(&mut self, client: u32) {
        if let Some(n) = self.running.get_mut(&client) {
            *n -= 1;
            if *n == 0 {
                self.running.remove(&client);
            }
        }
    }

    /// The daemon's process (set through [`crate::protocol::OWNER_PROPERTY`]).
    pub fn set_owner(&mut self, pid: Option<i32>) {
        self.owner = pid;
    }

    pub fn owner(&self) -> Option<i32> {
        self.owner
    }

    /// Whether any I/O runs (the device is running).
    pub fn any_running(&self) -> bool {
        !self.running.is_empty()
    }

    /// Clients running I/O that are not the daemon: apps recording Mico Mic.
    pub fn consumers(&self) -> u32 {
        self.running
            .keys()
            .filter(|c| self.owner.is_none() || self.known.get(c).copied() != self.owner)
            .count() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daemon_is_not_a_consumer() {
        let mut c = Clients::default();
        c.add(1, 500); // micod
        c.add(2, 700); // a browser
        c.start(1);
        assert_eq!(c.consumers(), 1, "unknown owner: everyone counts");
        c.set_owner(Some(500));
        assert_eq!(c.consumers(), 0);
        c.start(2);
        c.start(2);
        assert_eq!(c.consumers(), 1);
        c.stop(2);
        assert_eq!(c.consumers(), 1, "started twice, stopped once");
        c.stop(2);
        assert_eq!(c.consumers(), 0);
        assert!(c.any_running());
        c.remove(1);
        assert!(!c.any_running());
    }
}
