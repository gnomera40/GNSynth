pub(crate) const MAX_EQ_GAIN_DB: i8 = 12;
const GAIN_STEPS: usize = (2 * MAX_EQ_GAIN_DB + 1) as usize;
type Coefficients = [f32; 5];
const UNITY: Coefficients = [1.0, 0.0, 0.0, 0.0, 0.0];

pub(crate) struct EqPresets {
    bands: [[Coefficients; GAIN_STEPS]; 3],
    ramp_frames: u32,
}

impl EqPresets {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            bands: std::array::from_fn(|band| {
                std::array::from_fn(|step| {
                    coefficients(sample_rate, band, step as i8 - MAX_EQ_GAIN_DB)
                })
            }),
            ramp_frames: (sample_rate / 100).max(1),
        }
    }
}

// Low shelf, peaking filter (Q = 1), and high shelf (slope = 1).
// Coefficient formulas: https://www.w3.org/TR/audio-eq-cookbook/
fn coefficients(sample_rate: u32, band: usize, gain: i8) -> Coefficients {
    if gain == 0 {
        return UNITY;
    }
    let rate = f64::from(sample_rate);
    let frequency = [120.0_f64, 1000.0, 6000.0][band].min(rate * 0.45);
    let (sin, cos) = (std::f64::consts::TAU * frequency / rate).sin_cos();
    let a = 10.0_f64.powf(f64::from(gain) / 40.0);
    let plus = a + 1.0;
    let minus = a - 1.0;
    let shelf = (2.0 * a).sqrt() * sin;
    let alpha = sin * 0.5;

    let (b0, b1, b2, a0, a1, a2) = match band {
        0 => (
            a * (plus - minus * cos + shelf),
            2.0 * a * (minus - plus * cos),
            a * (plus - minus * cos - shelf),
            plus + minus * cos + shelf,
            -2.0 * (minus + plus * cos),
            plus + minus * cos - shelf,
        ),
        1 => (
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        ),
        _ => (
            a * (plus + minus * cos + shelf),
            -2.0 * a * (minus + plus * cos),
            a * (plus + minus * cos - shelf),
            plus - minus * cos + shelf,
            2.0 * (minus - plus * cos),
            plus - minus * cos - shelf,
        ),
    };
    [b0, b1, b2, a1, a2].map(|value| (value / a0) as f32)
}

struct StereoBiquad {
    coefficients: Coefficients,
    target: Coefficients,
    step: Coefficients,
    remaining: u32,
    delay: [[f32; 2]; 2],
}

impl Default for StereoBiquad {
    fn default() -> Self {
        Self {
            coefficients: UNITY,
            target: UNITY,
            step: [0.0; 5],
            remaining: 0,
            delay: [[0.0; 2]; 2],
        }
    }
}

impl StereoBiquad {
    fn ramp_to(&mut self, target: Coefficients, frames: u32) {
        if self.target == target {
            return;
        }
        self.target = target;
        self.step = std::array::from_fn(|i| (target[i] - self.coefficients[i]) / frames as f32);
        self.remaining = frames;
    }

    fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.remaining != 0 {
            for (coefficient, step) in self.coefficients.iter_mut().zip(self.step) {
                *coefficient += step;
            }
            self.remaining -= 1;
            if self.remaining == 0 {
                self.coefficients = self.target;
                if self.target == UNITY {
                    self.delay = [[0.0; 2]; 2];
                }
            }
        }
        if self.coefficients == UNITY {
            return (left, right);
        }
        let [b0, b1, b2, a1, a2] = self.coefficients;
        let [left, right] = std::array::from_fn(|side| {
            let input = [left, right][side];
            let [z1, z2] = &mut self.delay[side];
            let output = b0 * input + *z1;
            *z1 = b1 * input - a1 * output + *z2;
            *z2 = b2 * input - a2 * output;
            if z1.abs() < 1e-20 {
                *z1 = 0.0;
            }
            if z2.abs() < 1e-20 {
                *z2 = 0.0;
            }
            output
        });
        (left, right)
    }
}

#[derive(Default)]
pub(crate) struct ChannelEq {
    bands: [StereoBiquad; 3],
    gains: [i8; 3],
}

impl ChannelEq {
    pub(crate) fn set_gains(&mut self, gains: [i8; 3], presets: &EqPresets) {
        if self.gains == gains {
            return;
        }
        self.gains = gains;
        for (band, (filter, gain)) in self.bands.iter_mut().zip(gains).enumerate() {
            let step = (gain.clamp(-MAX_EQ_GAIN_DB, MAX_EQ_GAIN_DB) + MAX_EQ_GAIN_DB) as usize;
            filter.ramp_to(presets.bands[band][step], presets.ramp_frames);
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.gains != [0; 3] || self.bands.iter().any(|band| band.remaining != 0)
    }

    pub(crate) fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        self.bands
            .iter_mut()
            .fold((left, right), |(left, right), band| {
                band.process(left, right)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_gain(gains: [i8; 3], frequency: f32) -> f32 {
        let mut eq = ChannelEq::default();
        eq.set_gains(gains, &EqPresets::new(48_000));
        let (mut input_power, mut output_power) = (0.0, 0.0);
        for frame in 0..24_000 {
            let input = (std::f32::consts::TAU * frequency * frame as f32 / 48_000.0).sin();
            let (output, right) = eq.process(input, 0.0);
            assert_eq!(right, 0.0);
            if frame >= 4_800 {
                input_power += input * input;
                output_power += output * output;
            }
        }
        10.0 * (output_power / input_power).log10()
    }

    #[test]
    fn boosts_and_cuts_the_expected_frequency_ranges() {
        assert!((tone_gain([0; 3], 1000.0)).abs() < 0.001);
        assert!(tone_gain([12, 0, 0], 45.0) > 10.0);
        assert!(tone_gain([12, 0, 0], 1000.0).abs() < 0.2);
        assert!(tone_gain([0, -12, 0], 1000.0) < -11.5);
        assert!(tone_gain([0, 0, 12], 12_000.0) > 10.0);
    }

    #[test]
    fn returning_to_flat_restores_exact_bypass() {
        let presets = EqPresets::new(48_000);
        let mut eq = ChannelEq::default();
        eq.set_gains([12, -6, 6], &presets);
        for _ in 0..1000 {
            eq.process(0.1, -0.2);
        }
        eq.set_gains([0; 3], &presets);
        for _ in 0..presets.ramp_frames {
            eq.process(0.1, -0.2);
        }
        assert_eq!(eq.process(0.1, -0.2), (0.1, -0.2));
    }
}
