//! Hybrid logical time. Replica IDs break ties between simultaneous writers.
#![forbid(unsafe_code)]

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct ReplicaClock {
    pub millis: u64,
    pub logical: u16,
    pub replica: u16,
}

impl ReplicaClock {
    /// Advance on a local event (None) or receive. Never wrap or change identity.
    pub fn tick(self, now: u64, received: Option<Self>) -> Option<Self> {
        let remote = received.unwrap_or_default();
        let mut millis = now.max(self.millis).max(remote.millis);
        let previous = [Some(self), received]
            .into_iter()
            .flatten()
            .filter(|c| c.millis == millis)
            .map(|c| c.logical)
            .max();
        let logical = match previous {
            None => 0,
            Some(u16::MAX) => {
                millis = millis.checked_add(1)?;
                0
            }
            Some(n) => n + 1,
        };
        Some(Self {
            millis,
            logical,
            replica: self.replica,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skew_receive_and_overflow() {
        let a = ReplicaClock {
            replica: 1,
            ..Default::default()
        }
        .tick(100, None)
        .unwrap();
        let b = ReplicaClock { replica: 2, ..a };
        assert!(b > a);
        let local = a.tick(40, Some(b)).unwrap();
        assert!(local > b);
        assert_eq!(local.replica, 1);
        let ahead = ReplicaClock {
            millis: 200,
            logical: u16::MAX,
            ..b
        };
        assert_eq!(local.tick(30, Some(ahead)).unwrap().millis, 201);
        assert_eq!(
            ReplicaClock {
                millis: u64::MAX,
                ..ahead
            }
            .tick(0, None),
            None
        );
    }
}
