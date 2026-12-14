use super::{COUNTDOWN, Instant};

#[derive(Default, Copy, Clone, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Still,
    Pick,
    Undo,
    Review,
    Drain,
    Cancel,
    Done,
}

#[derive(Default, Copy, Clone, PartialEq)]
pub(super) struct Wave {
    pub phase: Phase,
    pub t: f32,
}

pub(super) fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) struct Motion {
    pub phase: Phase,
    pub start: Instant,
    pub next: Instant,
    pub amount: u64,
    reduced: bool,
}

impl Motion {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            phase: Phase::Still,
            start: now,
            next: now,
            amount: 0,
            #[cfg(not(target_arch = "wasm32"))]
            reduced: std::env::var_os("DISKBLOOM_REDUCE_MOTION").is_some(),
            #[cfg(target_arch = "wasm32")]
            reduced: unsafe { crate::host::reduced() != 0 },
        }
    }
    pub(super) fn reduced(&self) -> bool {
        self.reduced
    }
    pub fn play(&mut self, phase: Phase, n: u64) {
        self.phase = phase;
        self.start = Instant::now();
        self.amount = n;
        self.next = self.start;
    }
    pub fn time(&self) -> f32 {
        self.start.elapsed().as_secs_f32()
    }
    pub fn active(&self) -> bool {
        !self.reduced()
            && self.time()
                < match self.phase {
                    Phase::Pick | Phase::Undo => 1.35,
                    Phase::Review => 0.48,
                    Phase::Drain => COUNTDOWN.as_secs_f32(),
                    Phase::Cancel => 1.0,
                    Phase::Done => 0.95,
                    Phase::Still => 0.0,
                }
    }
    pub fn wave(&self) -> Wave {
        use Phase::*;
        let t = self.time();
        let p = match self.phase {
            Pick | Undo if t < 0.52 && !self.reduced => t / 0.52,
            Review => {
                if self.reduced {
                    1.0
                } else {
                    (t / 0.38).min(1.0)
                }
            }
            Cancel if t < 0.38 && !self.reduced => t / 0.38,
            Drain => {
                if self.reduced {
                    0.0
                } else {
                    (t / COUNTDOWN.as_secs_f32()).min(1.0)
                }
            }
            Done => (t / 0.95).min(1.0),
            _ => return Wave::default(),
        };
        Wave {
            phase: self.phase,
            t: p,
        }
    }
    pub fn seconds(&self) -> String {
        let t = COUNTDOWN.saturating_sub(self.start.elapsed()).as_secs_f32();
        if self.reduced {
            format!("{}s", t.ceil() as usize)
        } else {
            format!("{:.1}s", (t * 10.0).ceil() / 10.0)
        }
    }
}
