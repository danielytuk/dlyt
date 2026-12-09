use anyhow::{Context, Result, anyhow};
use std::fs::File;
use std::path::{Path, PathBuf};

pub const TARGET_SAMPLE_RATE: u32 = 44_100;
pub const TARGET_CHANNELS: usize = 2;

#[derive(Debug, Clone)]
pub struct DecodedAudio {
    /// Interleaved stereo float PCM, clamped to [-1.0, 1.0].
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: usize,
}

impl DecodedAudio {
    pub fn duration_seconds(&self) -> f32 {
        self.samples.len() as f32 / TARGET_CHANNELS as f32 / self.sample_rate as f32
    }
    pub fn mono(&self) -> Vec<f32> {
        stereo_to_mono(&self.samples)
    }
}

pub fn decode_to_44k_stereo(path: &Path) -> Result<Vec<f32>> {
    Ok(decode_to_44k_stereo_detailed(path)?.samples)
}

pub fn decode_to_44k_stereo_detailed(path: &Path) -> Result<DecodedAudio> {
    let source =
        decode_native(path).with_context(|| format!("failed to decode {}", path.display()))?;
    let stereo = to_stereo_interleaved(&source.samples, source.channels);
    let stereo_rate = source.sample_rate;
    let resampled = resample_interleaved_stereo(stereo, stereo_rate, TARGET_SAMPLE_RATE)?;
    Ok(DecodedAudio {
        samples: resampled,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
    })
}

struct NativeDecoded {
    samples: Vec<f32>,
    sample_rate: u32,
    channels: usize,
}

fn decode_native(path: &Path) -> Result<NativeDecoded> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|x| x.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?
        .format;
    let track = format
        .default_track()
        .ok_or_else(|| anyhow!("no default audio track"))?;
    let track_id = track.id;
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("unknown sample rate"))?;
    let channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(1);
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut samples = Vec::new();

    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let spec = *decoded.spec();
        let max_frames = decoded.capacity() as u64;
        let mut sample_buf = SampleBuffer::<f32>::new(max_frames, spec);
        sample_buf.copy_interleaved_ref(decoded);
        samples.extend_from_slice(sample_buf.samples());
    }
    if samples.is_empty() {
        return Err(anyhow!("no audio samples decoded"));
    }
    // Source sample count can have trailing incomplete frames; trim.
    let frames = samples.len() / channels.max(1);
    samples.truncate(frames * channels.max(1));
    Ok(NativeDecoded {
        samples,
        sample_rate,
        channels,
    })
}

pub fn to_stereo_interleaved(input: &[f32], channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    if channels == 2 {
        return input.to_vec();
    }
    let frames = input.len() / channels;
    let mut out = Vec::with_capacity(frames * 2);
    for frame in 0..frames {
        let base = frame * channels;
        if channels == 1 {
            let v = input[base];
            out.push(v);
            out.push(v);
        } else {
            let left = input[base];
            let right = input[base + 1];
            out.push(left);
            out.push(right);
        }
    }
    out
}

pub fn stereo_to_mono(stereo: &[f32]) -> Vec<f32> {
    stereo
        .chunks_exact(2)
        .map(|x| ((x[0] + x[1]) * 0.5).clamp(-1.0, 1.0))
        .collect()
}

pub fn resample_interleaved_stereo(
    input: Vec<f32>,
    input_rate: u32,
    output_rate: u32,
) -> Result<Vec<f32>> {
    resample_interleaved(input, input_rate, output_rate, 2)
}

pub fn resample_interleaved(
    input: Vec<f32>,
    input_rate: u32,
    output_rate: u32,
    channels: usize,
) -> Result<Vec<f32>> {
    if input_rate == output_rate {
        return Ok(input);
    }
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let channels = channels.max(1);
    let frames = input.len() / channels;
    if frames == 0 {
        return Ok(Vec::new());
    }

    let mut planar = vec![Vec::with_capacity(frames); channels];
    for frame in 0..frames {
        for ch in 0..channels {
            planar[ch].push(input[frame * channels + ch]);
        }
    }

    let ratio = output_rate as f64 / input_rate as f64;
    let chunk_size = 1024usize;
    let mut resampler = rubato::FftFixedIn::<f32>::new(
        input_rate as usize,
        output_rate as usize,
        chunk_size,
        1,
        channels,
    )
    .map_err(|e| anyhow!("resampler init: {e}"))?;
    let mut output_planar: Vec<Vec<f32>> = vec![Vec::new(); channels];
    let mut pos = 0usize;
    while pos + chunk_size <= frames {
        let chunk: Vec<Vec<f32>> = planar
            .iter()
            .map(|ch| ch[pos..pos + chunk_size].to_vec())
            .collect();
        let out = rubato::Resampler::process(&mut resampler, &chunk, None)
            .map_err(|e| anyhow!("resample: {e}"))?;
        for ch in 0..channels {
            output_planar[ch].extend_from_slice(&out[ch]);
        }
        pos += chunk_size;
    }
    // Process final padded chunk if needed.
    if pos < frames {
        let remaining = frames - pos;
        let mut chunk: Vec<Vec<f32>> = planar
            .iter()
            .map(|ch| {
                let mut v = ch[pos..].to_vec();
                v.resize(chunk_size, 0.0);
                v
            })
            .collect();
        let out = rubato::Resampler::process(&mut resampler, &chunk, None)
            .map_err(|e| anyhow!("resample tail: {e}"))?;
        let wanted = ((remaining as f64 * ratio).ceil() as usize).min(out[0].len());
        for ch in 0..channels {
            output_planar[ch].extend_from_slice(&out[ch][..wanted]);
        }
        // Reset not needed; drop resampler.
        let _ = &mut chunk;
    }

    let expected = ((frames as f64 * ratio).round() as usize).max(1);
    let out_frames = output_planar
        .get(0)
        .map(|x| x.len())
        .unwrap_or(0)
        .min(expected.max(1));
    let mut out = Vec::with_capacity(out_frames * channels);
    for frame in 0..out_frames {
        for ch in 0..channels {
            out.push(
                output_planar[ch]
                    .get(frame)
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(-1.0, 1.0),
            );
        }
    }
    Ok(out)
}

/// Simple bounded 16 kHz mono resampling for fingerprinting. Shazam recognition is robust to
/// linear interpolation; output encoding uses rubato above.
pub fn samples_16k_mono(stereo_44k: &[f32]) -> Vec<f32> {
    let mono = stereo_to_mono(stereo_44k);
    let ratio = TARGET_SAMPLE_RATE as f32 / 16_000.0;
    let out_len = (mono.len() as f32 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f32 * ratio;
        let idx = src.floor() as usize;
        let frac = src - idx as f32;
        let a = mono.get(idx).copied().unwrap_or(0.0);
        let b = mono.get(idx + 1).copied().unwrap_or(a);
        out.push((a + (b - a) * frac).clamp(-1.0, 1.0));
    }
    out
}

pub fn shazam_windows_16k(stereo_44k: &[f32]) -> Vec<Vec<f32>> {
    let mono = samples_16k_mono(stereo_44k);
    let slice_len = 10 * 16_000;
    let max_start = mono.len().saturating_sub(slice_len + 800);
    let duration = mono.len() as f32 / 16_000.0;
    let mut starts = Vec::new();
    if mono.len() <= slice_len {
        starts.push(0);
    } else {
        let candidates = [
            (8.0 * 16_000.0) as usize,
            (duration * 0.40 * 16_000.0) as usize,
            (duration * 0.70 * 16_000.0) as usize,
        ];
        for s in candidates {
            let s = s.min(max_start);
            if !starts
                .iter()
                .any(|x: &usize| (*x as i64 - s as i64).abs() < (5 * 16_000))
            {
                starts.push(s);
            }
        }
    }
    starts.truncate(3);
    let mut out = Vec::new();
    for start in starts {
        let mut slice = mono
            .get(start..start + slice_len)
            .unwrap_or(&mono[start..])
            .to_vec();
        if slice.len() < slice_len {
            slice.resize(slice_len, 0.0);
        }
        out.push(slice);
    }
    if out.is_empty() {
        out.push(mono);
    }
    out
}

#[cfg(feature = "mp3")]
pub fn encode_mp3(stereo_44k: &[f32], output: &Path) -> Result<()> {
    use mp3lame_encoder::{Bitrate, Builder, FlushNoGap, InterleavedPcm, Quality};

    let mut encoder = Builder::new()
        .ok_or_else(|| anyhow!("failed to create LAME builder"))?
        .with_num_channels(2)
        .map_err(|e| anyhow!("LAME channels: {e}"))?
        .with_sample_rate(TARGET_SAMPLE_RATE)
        .map_err(|e| anyhow!("LAME sample rate: {e}"))?
        .with_brate(Bitrate::Kbps128)
        .map_err(|e| anyhow!("LAME bitrate: {e}"))?
        .with_quality(Quality::Good)
        .map_err(|e| anyhow!("LAME quality: {e}"))?
        .build()
        .map_err(|e| anyhow!("LAME build: {e}"))?;

    let pcm = f32_to_i16(stereo_44k);
    let frames_per_chunk = 1152;
    let samples_per_chunk = frames_per_chunk * TARGET_CHANNELS;
    let mut encoded = Vec::new();
    for chunk in pcm.chunks(samples_per_chunk) {
        let owned;
        let input = if chunk.len() == samples_per_chunk {
            chunk
        } else {
            owned = {
                let mut x = chunk.to_vec();
                x.resize(samples_per_chunk, 0);
                x
            };
            &owned
        };
        let mut out_buf =
            Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(frames_per_chunk));
        let encoded_size = encoder
            .encode(InterleavedPcm(input), out_buf.spare_capacity_mut())
            .map_err(|e| anyhow!("LAME encode: {e}"))?;
        unsafe {
            out_buf.set_len(out_buf.len() + encoded_size);
        }
        let out_len_before = encoded.len();
        encoded.extend_from_slice(&out_buf);
        let _ = out_len_before;
    }
    let mut tail = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(0));
    let flushed = encoder
        .flush::<FlushNoGap>(tail.spare_capacity_mut())
        .map_err(|e| anyhow!("LAME flush: {e}"))?;
    unsafe {
        tail.set_len(tail.len() + flushed);
    }
    encoded.extend_from_slice(&tail);
    atomic_write_new(output, &encoded)
}

#[cfg(not(feature = "mp3"))]
pub fn encode_mp3(_stereo_44k: &[f32], _output: &Path) -> Result<()> {
    Err(anyhow!("MP3 support not compiled (enable feature `mp3`)"))
}

#[cfg(feature = "flac")]
pub fn encode_flac(stereo_44k: &[f32], output: &Path) -> Result<()> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    let pcm_i32 = f32_to_i16(stereo_44k)
        .into_iter()
        .map(i32::from)
        .collect::<Vec<_>>();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| anyhow!("FLAC config: {e:?}"))?;
    let source = flacenc::source::MemSource::from_samples(
        &pcm_i32,
        TARGET_CHANNELS,
        16,
        TARGET_SAMPLE_RATE as usize,
    );
    let flac_stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("FLAC encode: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| anyhow!("FLAC serialize: {e:?}"))?;
    let mut serialized = sink.as_slice().to_vec();
    // flacenc emits fixed-frame numbering, including a short final frame. Symphonia infers
    // fixed-vs-variable blocking from STREAMINFO min==max; align metadata without touching PCM.
    if serialized.len() >= 12 && serialized.starts_with(b"fLaC") && (serialized[4] & 0x7f) == 0 {
        let max_block = [serialized[10], serialized[11]];
        serialized[8..10].copy_from_slice(&max_block);
    }
    atomic_write_new(output, &serialized)
}

#[cfg(not(feature = "flac"))]
pub fn encode_flac(_stereo_44k: &[f32], _output: &Path) -> Result<()> {
    Err(anyhow!("FLAC support not compiled (enable feature `flac`)"))
}

pub fn encode_audio(
    stereo_44k: &[f32],
    output: &Path,
    format: crate::model::OutputFormat,
) -> Result<()> {
    match format {
        crate::model::OutputFormat::Mp3 => encode_mp3(stereo_44k, output),
        crate::model::OutputFormat::Flac => encode_flac(stereo_44k, output),
    }
}

pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|x| {
            let clamped = x.clamp(-1.0, 1.0);
            (clamped * i16::MAX as f32).round() as i16
        })
        .collect()
}

pub fn atomic_write_new(output: &Path, data: &[u8]) -> Result<()> {
    if output.exists() {
        return Err(anyhow!("output already exists: {}", output.display()));
    }
    let tmp = output.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, data)?;
    match std::fs::rename(&tmp, output) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.into())
        }
    }
}

pub fn generated_test_wav(path: &Path, seconds: u32, freq: f32) -> Result<()> {
    generated_test_wav_rate(path, seconds, freq, 44_100)
}

pub fn generated_test_wav_rate(
    path: &Path,
    seconds: u32,
    freq: f32,
    sample_rate: u32,
) -> Result<()> {
    let samples = (sample_rate * seconds).max(1);
    // Minimal RIFF/WAVE PCM writer for tests and smoke checks.
    let byte_rate = sample_rate * 2;
    let block_align = 2u16;
    let data_len = samples * 2;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / sample_rate as f32;
        let v = ((t * freq * std::f32::consts::TAU).sin() * 0.2 * i16::MAX as f32) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, out)?;
    Ok(())
}

pub fn temp_path(ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!("dlyt-{}.{ext}", uuid::Uuid::new_v4()))
}
