//! The effect lanes as the audio thread sees them. Edits arrive through a lock-free queue and
//! are applied at block boundaries; every insertion, removal and on/off switch is crossfaded.
//! An effect that moves to another lane keeps its state.

use mico_bridge::Region;
use mico_bridge::shm::{MAX_EFFECTS, MAX_LANES, MAX_METERS, OUTPUT_PEAK, OUTPUT_RMS};

use crate::effect::{Effect, MAX_BLOCK, SAMPLE_RATE};

/// Crossfade length for chain edits.
const FADE_SAMPLES: f32 = SAMPLE_RATE as f32 * 0.010;

pub struct Slot {
    /// Telemetry slot (stable for the life of this effect).
    pub tel: usize,
    pub effect: Box<dyn Effect>,
    enabled: bool,
    removing: bool,
    /// Current wet amount 0..1.
    mix: f32,
    input: Level,
    output: Level,
    meters: [f32; MAX_METERS],
}

impl Slot {
    pub fn new(tel: usize, effect: Box<dyn Effect>, enabled: bool) -> Box<Slot> {
        Box::new(Slot {
            tel,
            effect,
            enabled,
            removing: false,
            mix: 0.0,
            input: Level::default(),
            output: Level::default(),
            meters: [0.0; MAX_METERS],
        })
    }

    fn target(&self) -> f32 {
        if self.enabled && !self.removing {
            1.0
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Level {
    power: f32,
    peak: f32,
}

impl Level {
    fn measure(&mut self, l: &[f32], r: &[f32], rms_coef: f32, peak_decay: f32) {
        let mut peak = 0.0f32;
        for (&l, &r) in l.iter().zip(r) {
            let sample = l.abs().max(r.abs());
            peak = peak.max(sample);
            self.power = rms_coef * self.power + (1.0 - rms_coef) * sample * sample;
        }
        self.peak = (self.peak * peak_decay).max(peak);
    }
}

/// Edits sent from the main thread.
pub enum Edit {
    /// A freshly loaded effect; it waits (silent) until a lane lists it.
    Insert {
        slot: Box<Slot>,
    },
    /// The ordered effects of a lane, by telemetry slot (`tels[..len]`).
    Lane {
        lane: usize,
        tels: [usize; MAX_EFFECTS],
        len: usize,
    },
    Remove {
        tel: usize,
    },
    Enable {
        tel: usize,
        on: bool,
    },
    Note {
        tel: usize,
        pitch: u8,
        velocity: u8,
    },
    Set {
        tel: usize,
        param: usize,
        value: f32,
    },
}

/// One lane's ordered effects.
pub struct Chain {
    /// Boxed so slots move between threads without the audio thread ever freeing memory.
    #[allow(clippy::vec_box)]
    slots: Vec<Box<Slot>>,
    a: [Vec<f32>; 2],
    b: [Vec<f32>; 2],
    rms_coef: f32,
    peak_fall: f32,
}

fn db(x: f32) -> f32 {
    if x <= 1e-9 {
        f32::NEG_INFINITY
    } else {
        20.0 * x.log10()
    }
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

impl Chain {
    pub fn new() -> Self {
        let buf = || [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]];
        Self {
            slots: Vec::with_capacity(MAX_EFFECTS),
            a: buf(),
            b: buf(),
            // ~50 ms RMS window, peak falls 20 dB/s
            rms_coef: (-1.0 / (0.050 * SAMPLE_RATE as f32)).exp(),
            peak_fall: 10f32.powf(-20.0 / 20.0 / SAMPLE_RATE as f32),
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Telemetry slots in processing order.
    pub fn tels(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots.iter().map(|s| s.tel)
    }

    fn find_mut(&mut self, tel: usize) -> Option<&mut Box<Slot>> {
        self.slots.iter_mut().find(|s| s.tel == tel)
    }

    fn take(&mut self, tel: usize) -> Option<Box<Slot>> {
        let i = self.slots.iter().position(|s| s.tel == tel)?;
        Some(self.slots.remove(i))
    }

    /// Runs the chain over stereo `io` in place, writing telemetry to `region`. Slots that
    /// finished fading out are stopped and handed to `retire`. Returns the chain's tail: how
    /// long it may still sound after silent input (the sum of its running effects').
    pub fn process(
        &mut self,
        io: [&mut [f32]; 2],
        sidechain: Option<[&[f32]; 2]>,
        region: &Region,
        retire: &mut dyn FnMut(Box<Slot>),
    ) -> u32 {
        let mut tail = 0u32;
        let [l, r] = io;
        let n = l.len().min(r.len()).min(MAX_BLOCK);
        let step = 1.0 / FADE_SAMPLES;
        let peak_decay = self.peak_fall.powi(n as i32);
        for s in self.slots.iter_mut() {
            s.input.measure(&l[..n], &r[..n], self.rms_coef, peak_decay);
            region.set_telemetry(s.tel, 0, db(s.input.power.sqrt()));
            region.set_telemetry(s.tel, 1, db(s.input.peak));

            let target = s.target();
            if s.mix == 0.0 && target == 0.0 {
                s.output = s.input;
                region.set_telemetry(s.tel, OUTPUT_RMS, db(s.output.power.sqrt()));
                region.set_telemetry(s.tel, OUTPUT_PEAK, db(s.output.peak));
                continue;
            }
            region.set_current(Some(s.tel));
            tail = tail.saturating_add(s.effect.tail());
            let nm = s.effect.info().meters.len().min(MAX_METERS);
            self.a[0][..n].copy_from_slice(&l[..n]);
            self.a[1][..n].copy_from_slice(&r[..n]);
            {
                let [ia, ib] = &self.a;
                let [oa, ob] = &mut self.b;
                s.effect.process_with_sidechain(
                    [&ia[..n], &ib[..n]],
                    sidechain,
                    [&mut oa[..n], &mut ob[..n]],
                    &mut s.meters[..nm],
                );
            }
            for (k, m) in s.meters[..nm].iter().enumerate() {
                region.set_telemetry(s.tel, 2 + k, *m);
            }
            if s.mix == 1.0 && target == 1.0 {
                l[..n].copy_from_slice(&self.b[0][..n]);
                r[..n].copy_from_slice(&self.b[1][..n]);
            } else {
                let mut g = s.mix;
                for i in 0..n {
                    g = if target > g {
                        (g + step).min(1.0)
                    } else {
                        (g - step).max(0.0)
                    };
                    l[i] = l[i] * (1.0 - g) + self.b[0][i] * g;
                    r[i] = r[i] * (1.0 - g) + self.b[1][i] * g;
                }
                s.mix = g;
            }
            s.output
                .measure(&l[..n], &r[..n], self.rms_coef, peak_decay);
            region.set_telemetry(s.tel, OUTPUT_RMS, db(s.output.power.sqrt()));
            region.set_telemetry(s.tel, OUTPUT_PEAK, db(s.output.peak));
        }
        region.set_current(None);
        while let Some(i) = self.slots.iter().position(|s| s.removing && s.mix == 0.0) {
            let mut s = self.slots.remove(i);
            s.effect.stop();
            retire(s);
        }
        tail
    }

    /// Stops every effect and hands them back (shutdown).
    pub fn drain(&mut self, retire: &mut dyn FnMut(Box<Slot>)) {
        for mut s in self.slots.drain(..) {
            s.effect.stop();
            retire(s);
        }
    }
}

/// Every lane, plus the loaded effects that are in none (they keep their state). The audio
/// thread's view; edits arrive at block boundaries.
pub struct Lanes {
    lanes: Vec<Chain>,
    /// Loaded effects in no lane.
    #[allow(clippy::vec_box)]
    pool: Vec<Box<Slot>>,
}

impl Default for Lanes {
    fn default() -> Self {
        Self::new()
    }
}

impl Lanes {
    pub fn new() -> Self {
        Self {
            lanes: (0..MAX_LANES).map(|_| Chain::new()).collect(),
            pool: Vec::with_capacity(MAX_EFFECTS),
        }
    }

    pub fn lane(&self, k: usize) -> &Chain {
        &self.lanes[k]
    }

    /// Applies an edit. Removed slots are handed to `retire` once they faded out (through
    /// [`Lanes::process`]), or at once when they were in no lane.
    pub fn apply(&mut self, e: Edit, retire: &mut dyn FnMut(Box<Slot>)) {
        match e {
            Edit::Insert { slot } => {
                if self.pool.len() < self.pool.capacity() {
                    self.pool.push(slot);
                } else {
                    retire(slot);
                }
            }
            Edit::Lane { lane, tels, len } => {
                let Some(target) = self.lanes.get_mut(lane) else {
                    return;
                };
                let tels = &tels[..len.min(MAX_EFFECTS)];
                // slots leaving this lane wait in the pool (unless on their way out)
                let mut i = 0;
                while i < target.slots.len() {
                    let s = &target.slots[i];
                    if s.removing || tels.contains(&s.tel) {
                        i += 1;
                    } else {
                        let s = target.slots.remove(i);
                        self.pool.push(s);
                    }
                }
                // the listed order, taking slots from this lane, the pool or other lanes
                for (pos, &tel) in tels.iter().enumerate() {
                    let found =
                        if let Some(i) = self.lanes[lane].slots.iter().position(|s| s.tel == tel) {
                            Some(self.lanes[lane].slots.remove(i))
                        } else if let Some(i) = self.pool.iter().position(|s| s.tel == tel) {
                            Some(self.pool.swap_remove(i))
                        } else {
                            self.lanes
                                .iter_mut()
                                .enumerate()
                                .filter(|(k, _)| *k != lane)
                                .find_map(|(_, c)| c.take(tel))
                        };
                    if let Some(s) = found {
                        let chain = &mut self.lanes[lane];
                        let at = pos.min(chain.slots.len());
                        chain.slots.insert(at, s);
                    }
                }
            }
            Edit::Remove { tel } => {
                if let Some(i) = self.pool.iter().position(|s| s.tel == tel) {
                    let mut s = self.pool.swap_remove(i);
                    s.effect.stop();
                    retire(s);
                } else if let Some(s) = self.lanes.iter_mut().find_map(|c| c.find_mut(tel)) {
                    s.removing = true;
                }
            }
            Edit::Enable { tel, on } => {
                if let Some(s) = self.find_mut(tel) {
                    if s.enabled && !on {
                        s.effect.release_notes();
                    }
                    s.enabled = on;
                }
            }
            Edit::Note {
                tel,
                pitch,
                velocity,
            } => {
                if let Some(s) = self.find_mut(tel)
                    && s.enabled
                    && !s.removing
                {
                    s.effect.play_note(pitch, velocity);
                }
            }
            Edit::Set { tel, param, value } => {
                if let Some(s) = self.find_mut(tel) {
                    s.effect.set_param(param, value);
                }
            }
        }
    }

    fn find_mut(&mut self, tel: usize) -> Option<&mut Box<Slot>> {
        if let Some(i) = self.pool.iter().position(|s| s.tel == tel) {
            return Some(&mut self.pool[i]);
        }
        self.lanes.iter_mut().find_map(|c| c.find_mut(tel))
    }

    /// Runs lane `k` over `io` in place.
    #[cfg(test)]
    fn process(
        &mut self,
        k: usize,
        io: [&mut [f32]; 2],
        region: &Region,
        retire: &mut dyn FnMut(Box<Slot>),
    ) {
        self.process_with_sidechain(k, io, None, region, retire);
    }

    pub fn process_with_sidechain(
        &mut self,
        k: usize,
        io: [&mut [f32]; 2],
        sidechain: Option<[&[f32]; 2]>,
        region: &Region,
        retire: &mut dyn FnMut(Box<Slot>),
    ) {
        if let Some(c) = self.lanes.get_mut(k) {
            let tail = c.process(io, sidechain, region, retire);
            region.lane(k).set_chain_tail(tail);
        }
    }

    /// Stops every effect and hands them back (shutdown).
    pub fn drain(&mut self, retire: &mut dyn FnMut(Box<Slot>)) {
        for c in &mut self.lanes {
            c.drain(retire);
        }
        for mut s in self.pool.drain(..) {
            s.effect.stop();
            retire(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_ipc::{PluginFormat, PluginInfo};

    /// Multiplies left by `g` and right by `-g`, so the sides stay distinguishable.
    struct Gain {
        info: PluginInfo,
        g: f32,
    }

    impl Effect for Gain {
        fn info(&self) -> &PluginInfo {
            &self.info
        }
        fn values(&self) -> Vec<f32> {
            vec![self.g]
        }
        fn latency(&self) -> u32 {
            0
        }
        fn set_param(&mut self, _i: usize, v: f32) {
            self.g = v;
        }
        fn process_stereo(&mut self, i: [&[f32]; 2], o: [&mut [f32]; 2], _m: &mut [f32]) {
            let [ol, or] = o;
            for (o, i) in ol.iter_mut().zip(i[0]) {
                *o = i * self.g;
            }
            for (o, i) in or.iter_mut().zip(i[1]) {
                *o = i * self.g;
            }
        }
    }

    fn gain(g: f32) -> Box<dyn Effect> {
        Box::new(Gain {
            info: PluginInfo {
                reference: "test:gain".into(),
                format: PluginFormat::Clap,
                name: "gain".into(),
                vendor: String::new(),
                path: String::new(),
                note_input: false,
                native_editor: false,
                sidechain_inputs: 0,
                audio_inputs: 2,
                audio_outputs: 2,
                params: vec![],
                meters: vec![],
                unsupported: None,
            },
            g,
        })
    }

    fn lane_edit(lane: usize, list: &[usize]) -> Edit {
        let mut tels = [0; MAX_EFFECTS];
        tels[..list.len()].copy_from_slice(list);
        Edit::Lane {
            lane,
            tels,
            len: list.len(),
        }
    }

    fn running(tel: usize, g: f32) -> Box<Slot> {
        let mut s = Slot::new(tel, gain(g), true);
        s.mix = 1.0;
        s
    }

    fn run(c: &mut Lanes, k: usize, r: &Region, blocks: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut ls, mut rs) = (Vec::new(), Vec::new());
        for _ in 0..blocks {
            let (mut l, mut rr) = (vec![1.0f32; 256], vec![0.5f32; 256]);
            c.process(k, [&mut l, &mut rr], r, &mut |_| {});
            ls.extend(l);
            rs.extend(rr);
        }
        (ls, rs)
    }

    #[test]
    fn inserted_effect_fades_in_without_steps() {
        let r = Region::create(48_000).unwrap();
        let mut c = Lanes::new();
        c.apply(
            Edit::Insert {
                slot: Slot::new(0, gain(0.0), true),
            },
            &mut |_| {},
        );
        c.apply(lane_edit(0, &[0]), &mut |_| {});
        let (out, _) = run(&mut c, 0, &r, 8);
        assert!((out[0] - 1.0).abs() < 0.01);
        assert_eq!(*out.last().unwrap(), 0.0);
        let max_step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 0.01, "step {max_step}");
    }

    #[test]
    fn an_effect_in_no_lane_is_silent_and_lanes_keep_sides_apart() {
        let r = Region::create(48_000).unwrap();
        let mut c = Lanes::new();
        c.apply(
            Edit::Insert {
                slot: running(4, 0.5),
            },
            &mut |_| {},
        );
        let (l, rr) = run(&mut c, 0, &r, 2);
        assert!(l.iter().all(|&x| x == 1.0) && rr.iter().all(|&x| x == 0.5));
        c.apply(lane_edit(0, &[4]), &mut |_| {});
        let (l, rr) = run(&mut c, 0, &r, 2);
        assert!(l.iter().all(|&x| x == 0.5), "left processed");
        assert!(
            rr.iter().all(|&x| x == 0.25),
            "right processed on its own side"
        );
    }

    #[test]
    fn moving_an_effect_between_lanes_keeps_it_running() {
        let r = Region::create(48_000).unwrap();
        let mut c = Lanes::new();
        for tel in [0, 1] {
            c.apply(
                Edit::Insert {
                    slot: running(tel, 0.5),
                },
                &mut |_| {},
            );
        }
        c.apply(lane_edit(0, &[0, 1]), &mut |_| {});
        let (l, _) = run(&mut c, 0, &r, 1);
        assert!((l[0] - 0.25).abs() < 1e-6);
        // split: 1 moves to lane 3 without fading in again
        c.apply(lane_edit(0, &[0]), &mut |_| {});
        c.apply(lane_edit(3, &[1]), &mut |_| {});
        assert_eq!(c.lane(0).tels().collect::<Vec<_>>(), [0]);
        assert_eq!(c.lane(3).tels().collect::<Vec<_>>(), [1]);
        let (l3, _) = run(&mut c, 3, &r, 1);
        assert!(
            l3.iter().all(|&x| (x - 0.5).abs() < 1e-6),
            "no fade-in: state kept"
        );
        // listing it in another lane takes it from lane 3
        c.apply(lane_edit(5, &[1, 0]), &mut |_| {});
        assert!(c.lane(0).is_empty() && c.lane(3).is_empty());
        assert_eq!(c.lane(5).tels().collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn removal_fades_out_and_retires() {
        let r = Region::create(48_000).unwrap();
        let mut c = Lanes::new();
        c.apply(
            Edit::Insert {
                slot: running(3, 0.5),
            },
            &mut |_| {},
        );
        c.apply(
            Edit::Insert {
                slot: running(5, 0.5),
            },
            &mut |_| {},
        );
        c.apply(lane_edit(1, &[3]), &mut |_| {});
        c.apply(Edit::Remove { tel: 3 }, &mut |_| {});
        let mut retired = vec![];
        for _ in 0..4 {
            let (mut l, mut rr) = (vec![1.0f32; 256], vec![1.0f32; 256]);
            c.process(1, [&mut l, &mut rr], &r, &mut |s| retired.push(s.tel));
        }
        assert_eq!(retired, vec![3]);
        assert!(c.lane(1).is_empty());
        // an effect in no lane leaves at once
        c.apply(Edit::Remove { tel: 5 }, &mut |s| retired.push(s.tel));
        assert_eq!(retired, vec![3, 5]);
    }

    #[test]
    fn effects_run_in_order_and_report_input_level() {
        let r = Region::create(48_000).unwrap();
        let mut c = Lanes::new();
        for (tel, g) in [(0, 0.5), (1, 0.5)] {
            c.apply(
                Edit::Insert {
                    slot: running(tel, g),
                },
                &mut |_| {},
            );
        }
        c.apply(lane_edit(2, &[0, 1]), &mut |_| {});
        let (out, _) = run(&mut c, 2, &r, 40);
        assert!((out.last().unwrap() - 0.25).abs() < 1e-6);
        // second effect sees half the level of the first: about -6 dB
        let d = r.telemetry(0, 0) - r.telemetry(1, 0);
        assert!((d - 6.02).abs() < 0.1, "{d}");
    }
}
