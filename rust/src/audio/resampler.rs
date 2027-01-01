//! Kaiser-windowed polyphase sinc resampler. The ratio can change while running, which lets us absorb drift between
//! the sound card clock and the network timeline inaudibly.

use std::f64::consts::PI;

const TAPS: usize = 32;
const PHASES: usize = 512;
const KAISER_BETA: f64 = 9.0;
const CENTER: usize = TAPS / 2 - 1;

pub struct SincResampler {
    table: Vec<[f32; TAPS]>,
    input: Vec<[f32; 2]>,
    position: f64,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..32 {
        term *= x * x / (4.0 * (k * k) as f64);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

impl SincResampler {
    pub fn new(input_rate: f64, output_rate: f64) -> SincResampler {
        let cutoff = (output_rate / input_rate).min(1.0) * 0.95;
        let table = (0..=PHASES)
            .map(|phase| {
                let fraction = phase as f64 / PHASES as f64;
                let taps: [f64; TAPS] = std::array::from_fn(|tap| {
                    let x = tap as f64 - CENTER as f64 - fraction;
                    let angle = PI * cutoff * x;
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { angle.sin() / angle };
                    let t = x / (TAPS / 2) as f64;
                    let window = (1.0 - t * t).max(0.0);
                    if window == 0.0 {
                        0.0
                    } else {
                        sinc * bessel_i0(KAISER_BETA * window.sqrt()) / bessel_i0(KAISER_BETA)
                    }
                });
                let sum: f64 = taps.iter().sum();
                taps.map(|t| (t / sum) as f32)
            })
            .collect();
        SincResampler { table, input: Vec::with_capacity(8192), position: CENTER as f64 }
    }

    pub fn push(&mut self, left: f32, right: f32) {
        self.input.push([left, right]);
    }

    /// Passes on as many output frames as the input allows. `step`: input frames per output frame.
    pub fn pull(&mut self, step: f64, mut output: impl FnMut(f32, f32)) {
        loop {
            let index = self.position as usize;
            if index + TAPS / 2 >= self.input.len() {
                break;
            }
            let scaled = (self.position - index as f64) * PHASES as f64;
            let phase = scaled as usize;
            let blend = (scaled - phase as f64) as f32;
            let (a, b) = (&self.table[phase], &self.table[phase + 1]);
            let (mut left, mut right) = (0.0, 0.0);
            for (tap, [l, r]) in self.input[index - CENTER..index - CENTER + TAPS].iter().enumerate() {
                let coefficient = a[tap] + (b[tap] - a[tap]) * blend;
                left += coefficient * l;
                right += coefficient * r;
            }
            output(left, right);
            self.position += step;
        }
        let discard = (self.position as usize - CENTER).min(self.input.len());
        self.input.drain(..discard);
        self.position -= discard as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_a_tone() {
        const INPUT: f64 = 48000.0;
        const OUTPUT: f64 = 44100.0;
        const HZ: f64 = 1000.0;
        let mut resampler = SincResampler::new(INPUT, OUTPUT);
        let mut output = Vec::new();
        for i in 0..48000 {
            let sample = (2.0 * PI * HZ * i as f64 / INPUT).sin() as f32;
            resampler.push(sample, sample);
            if i % 480 == 479 {
                resampler.pull(INPUT / OUTPUT, |l, _| output.push(l as f64));
            }
        }
        assert!((43000..44200).contains(&output.len()));

        // Away from the start and end transients, separates 1 kHz power from everything else.
        let count = 22050;
        let (mut re, mut im, mut power) = (0.0, 0.0, 0.0);
        for (i, value) in output.iter().enumerate().skip(4410).take(count) {
            let angle = 2.0 * PI * HZ * i as f64 / OUTPUT;
            re += value * angle.cos();
            im += value * angle.sin();
            power += value * value;
        }
        let tone = 2.0 * (re * re + im * im) / count as f64;
        let snr = 10.0 * (tone / (power - tone).max(1e-12)).log10();
        let amplitude = 2.0 * (re * re + im * im).sqrt() / count as f64;
        println!("amplitude {amplitude:.4}, SNR {snr:.0} dB");
        assert!((amplitude - 1.0).abs() < 0.01 && snr > 80.0);
    }
}
