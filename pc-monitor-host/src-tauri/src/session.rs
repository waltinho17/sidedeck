//! Lowest and highest temperatures since SideDeck started, or since the phone
//! asked to start over. Kept here and not on the phone, so a peak reached
//! with the phone unplugged or its page reloading isn't lost.

use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
struct Range {
    /// None while the sensor isn't answering.
    now: Option<f32>,
    min: f32,
    max: f32,
    /// When the highest was first reached, in Unix milliseconds.
    max_at: u64,
}

#[derive(Serialize, Clone, Default, Debug)]
pub struct Session {
    since: u64,
    cpu: Option<Range>,
    gpu: Option<Range>,
}

impl Session {
    pub fn new(now_ms: u64) -> Self {
        Self { since: now_ms, ..Default::default() }
    }

    pub fn update(&mut self, cpu: Option<f32>, gpu: Option<f32>, now_ms: u64) {
        for (range, value) in [(&mut self.cpu, cpu), (&mut self.gpu, gpu)] {
            // Sensors report 0 or nonsense while waking up.
            let value = value.filter(|t| (1.0..150.0).contains(t));
            match (range.as_mut(), value) {
                (None, Some(t)) => *range = Some(Range { now: value, min: t, max: t, max_at: now_ms }),
                (Some(r), Some(t)) => {
                    r.min = r.min.min(t);
                    if t > r.max {
                        r.max = t;
                        r.max_at = now_ms;
                    }
                    r.now = value;
                }
                (Some(r), None) => r.now = None,
                (None, None) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_extremes_and_when() {
        let mut s = Session::new(1);
        s.update(Some(50.0), None, 10);
        s.update(Some(80.0), None, 20);
        s.update(Some(80.0), None, 30);
        s.update(Some(40.0), None, 40);
        assert_eq!(s.cpu, Some(Range { now: Some(40.0), min: 40.0, max: 80.0, max_at: 20 }));
        assert_eq!(s.gpu, None);
    }

    #[test]
    fn ignores_bad_readings() {
        let mut s = Session::new(1);
        s.update(Some(0.0), Some(f32::NAN), 10);
        assert_eq!((s.cpu, s.gpu), (None, None));
        s.update(Some(50.0), Some(f32::MAX), 20);
        s.update(Some(0.0), None, 30);
        assert_eq!(s.cpu, Some(Range { now: None, min: 50.0, max: 50.0, max_at: 20 }));
        assert_eq!(s.gpu, None);
    }
}
