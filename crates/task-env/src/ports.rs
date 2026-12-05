//! `HARNESS_ENV_PORT`: a local port reserved per environment name.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

/// Ports handed to environments.
pub const PORT_RANGE: RangeInclusive<u16> = 41000..=41999;

/// The port reserved for `name` in `ports`: the one it already holds, or the
/// lowest in [`PORT_RANGE`] no other name holds and `is_free` accepts (the
/// app passes a bind test on 127.0.0.1). `None` when the range is used up.
pub fn reserve(
    ports: &mut BTreeMap<String, u16>,
    name: &str,
    is_free: impl Fn(u16) -> bool,
) -> Option<u16> {
    if let Some(&port) = ports.get(name) {
        return Some(port);
    }
    let held: Vec<u16> = ports.values().copied().collect();
    let mut range = PORT_RANGE;
    let port = range.find(|p| !held.contains(p) && is_free(*p))?;
    ports.insert(name.to_string(), port);
    Some(port)
}

/// Give `name`'s port back (its task is gone and its record closed).
pub fn release(ports: &mut BTreeMap<String, u16>, name: &str) {
    ports.remove(name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_its_port() {
        let mut ports = BTreeMap::new();
        let first = reserve(&mut ports, "a", |_| true).unwrap();
        assert_eq!(first, 41000);
        // Even when it is busy now: it is the environment's own server.
        assert_eq!(reserve(&mut ports, "a", |_| false), Some(first));
    }

    #[test]
    fn a_new_name_skips_held_and_busy_ports() {
        let mut ports = BTreeMap::new();
        reserve(&mut ports, "a", |_| true).unwrap();
        assert_eq!(reserve(&mut ports, "b", |p| p != 41001), Some(41002));
        release(&mut ports, "a");
        assert_eq!(reserve(&mut ports, "c", |_| true), Some(41000));
    }

    #[test]
    fn a_full_range_reserves_nothing() {
        let mut ports = BTreeMap::new();
        assert_eq!(reserve(&mut ports, "a", |_| false), None);
        assert!(ports.is_empty());
    }
}
