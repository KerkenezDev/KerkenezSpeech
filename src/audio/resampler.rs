use std::f64::consts::PI;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn lowpass(sample_rate: f64, cutoff_hz: f64, q: f64) -> Self {
        let w0 = 2.0 * PI * (cutoff_hz / sample_rate);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);

        let a0 = 1.0 + alpha;
        let b0 = ((1.0 - cos_w0) * 0.5) / a0;
        let b1 = (1.0 - cos_w0) / a0;
        let b2 = b0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;

        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        // Transposed Direct Form II
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Stateful streaming downmixer + 4th-order Butterworth low-pass anti-aliasing filter
/// + continuous-phase fractional resampler targeting 16,000 Hz mono float32.
pub struct StreamingResampler {
    input_rate: u32,
    channels: usize,
    ratio: f64,
    phase: f64,
    has_prev: bool,
    prev_sample: f32,
    lpf_stage1: Option<Biquad>,
    lpf_stage2: Option<Biquad>,
    mono_scratch: Vec<f32>,
}

impl StreamingResampler {
    pub fn new(input_rate: u32, channels: u16) -> Self {
        let rate = input_rate.max(8_000);
        let ch = (channels as usize).max(1);
        let ratio = rate as f64 / TARGET_SAMPLE_RATE as f64;

        // 4th-order Butterworth cascade when downsampling (cutoff 7200 Hz < 8000 Hz Nyquist)
        let (s1, s2) = if rate > TARGET_SAMPLE_RATE {
            let cutoff = 7_200.0_f64.min((rate as f64) * 0.45);
            // 4th-order Butterworth Q values: 0.54119610 and 1.30656296
            (
                Some(Biquad::lowpass(rate as f64, cutoff, 0.54119610)),
                Some(Biquad::lowpass(rate as f64, cutoff, 1.30656296)),
            )
        } else {
            (None, None)
        };

        Self {
            input_rate: rate,
            channels: ch,
            ratio,
            phase: 0.0,
            has_prev: false,
            prev_sample: 0.0,
            lpf_stage1: s1,
            lpf_stage2: s2,
            mono_scratch: Vec::with_capacity(4096),
        }
    }

    pub fn process_interleaved(&mut self, interleaved: &[f32], out_16k: &mut Vec<f32>) {
        out_16k.clear();
        let frames = interleaved.len() / self.channels;
        if frames == 0 {
            return;
        }

        self.mono_scratch.clear();
        self.mono_scratch.reserve(frames);

        let inv_ch = 1.0 / (self.channels as f32);
        for f in 0..frames {
            let base = f * self.channels;
            let mut sum = 0.0f32;
            for c in 0..self.channels {
                sum += interleaved[base + c];
            }
            let mut m = (sum * inv_ch) as f64;
            if let (Some(b1), Some(b2)) = (self.lpf_stage1.as_mut(), self.lpf_stage2.as_mut()) {
                m = b2.process(b1.process(m));
            }
            self.mono_scratch.push(m as f32);
        }

        if self.input_rate == TARGET_SAMPLE_RATE {
            out_16k.extend_from_slice(&self.mono_scratch);
            return;
        }

        // Virtual stream indexing:
        // index -1 is `self.prev_sample` (if `has_prev`), indices 0..frames are `mono_scratch`.
        // `phase` is the fractional position relative to index 0 of the current chunk.
        if !self.has_prev {
            self.prev_sample = self.mono_scratch[0];
            self.has_prev = true;
        }

        let max_pos = (frames - 1) as f64;
        while self.phase <= max_pos {
            let sample = if self.phase < 0.0 {
                let frac = self.phase + 1.0; // between -1 (prev_sample) and 0 (mono_scratch[0])
                self.prev_sample as f64 * (1.0 - frac) + self.mono_scratch[0] as f64 * frac
            } else {
                let idx0 = self.phase.floor() as usize;
                let idx1 = (idx0 + 1).min(frames - 1);
                let frac = self.phase - (idx0 as f64);
                self.mono_scratch[idx0] as f64 * (1.0 - frac)
                    + self.mono_scratch[idx1] as f64 * frac
            };

            out_16k.push(sample as f32);
            self.phase += self.ratio;
        }

        // Advance phase origin to the next chunk (`frames` becomes 0)
        self.phase -= frames as f64;
        self.prev_sample = self.mono_scratch[frames - 1];
    }
}

pub fn compute_rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -100.0;
    }
    let mut sum_sq = 0.0f64;
    for &s in samples {
        sum_sq += (s as f64) * (s as f64);
    }
    let rms = (sum_sq / (samples.len() as f64)).sqrt();
    if rms <= 1e-9 {
        -100.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

/// Silence gate with hangover (in 16kHz samples) so Open-Mic mode avoids burning CPU
/// on ambient room noise while keeping trailing word endings intact.
pub struct SilenceGate {
    threshold_db: f32,
    hangover_samples: usize,
    remaining_hangover: usize,
}

impl SilenceGate {
    pub fn new(threshold_db: f32, hangover_ms: u32) -> Self {
        let hangover_samples = ((TARGET_SAMPLE_RATE as u64 * hangover_ms as u64) / 1000) as usize;
        Self {
            threshold_db,
            hangover_samples,
            remaining_hangover: 0,
        }
    }

    /// Returns `true` if this chunk should be forwarded to ASR.
    pub fn should_forward(&mut self, samples_16k: &[f32]) -> bool {
        if samples_16k.is_empty() {
            return false;
        }
        let db = compute_rms_db(samples_16k);
        if db >= self.threshold_db {
            self.remaining_hangover = self.hangover_samples;
            true
        } else if self.remaining_hangover > 0 {
            self.remaining_hangover = self.remaining_hangover.saturating_sub(samples_16k.len());
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_wave(rate: u32, freq: f64, len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| (2.0 * PI * freq * (i as f64) / (rate as f64)).sin() as f32)
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        let s: f64 = samples.iter().map(|&x| (x as f64) * (x as f64)).sum();
        (s / samples.len() as f64).sqrt()
    }

    #[test]
    fn resampler_preserves_passband_and_attenuates_aliasing() {
        // 440 Hz passband at 48 kHz -> 16 kHz
        let mut r1 = StreamingResampler::new(48_000, 1);
        let in_440 = sine_wave(48_000, 440.0, 48_000);
        let mut out_440 = Vec::new();
        r1.process_interleaved(&in_440, &mut out_440);
        assert!((out_440.len() as i32 - 16_000).abs() <= 2);
        let pass_rms = rms(&out_440[1600..]);
        assert!(pass_rms > 0.65, "440Hz passband RMS too low: {pass_rms}");

        // 18 kHz tone (above 8 kHz Nyquist of 16 kHz) must be strongly attenuated
        let mut r2 = StreamingResampler::new(48_000, 1);
        let in_18k = sine_wave(48_000, 18_000.0, 48_000);
        let mut out_18k = Vec::new();
        r2.process_interleaved(&in_18k, &mut out_18k);
        let stop_rms = rms(&out_18k[1600..]);
        assert!(stop_rms < 0.05, "18kHz aliasing not attenuated: {stop_rms}");
    }

    #[test]
    fn resampler_is_continuous_across_chunk_boundaries() {
        let full = sine_wave(44_100, 440.0, 44_100);
        let mut whole_r = StreamingResampler::new(44_100, 1);
        let mut whole_out = Vec::new();
        whole_r.process_interleaved(&full, &mut whole_out);

        let mut chunked_r = StreamingResampler::new(44_100, 1);
        let mut chunked_out = Vec::new();
        let mut scratch = Vec::new();
        for chunk in full.chunks(441) {
            chunked_r.process_interleaved(chunk, &mut scratch);
            chunked_out.extend_from_slice(&scratch);
        }

        assert_eq!(whole_out.len(), chunked_out.len());
        let max_diff = whole_out
            .iter()
            .zip(chunked_out.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_diff < 1e-4, "chunk boundary drift detected: {max_diff}");
    }

    #[test]
    fn silence_gate_respects_hangover() {
        let mut gate = SilenceGate::new(-40.0, 500);
        let loud = vec![0.1f32; 1600]; // -20 dB
        let quiet = vec![0.0001f32; 4000]; // -80 dB (250 ms)

        assert!(gate.should_forward(&loud));
        assert!(gate.should_forward(&quiet)); // within 500ms hangover
        assert!(gate.should_forward(&quiet)); // consumes remaining hangover
        assert!(!gate.should_forward(&quiet)); // hangover expired
    }
}
