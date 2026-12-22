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
    let stereo = into_stereo_interleaved(source.samples, source.channels);
    let stereo_rate = source.sample_rate;
    let resampled = resample_interleaved_stereo(stereo, stereo_rate, TARGET_SAMPLE_RATE)?;
    Ok(DecodedAudio {
        samples: resampled,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: TARGET_CHANNELS,
    })
}

/// Result of a strict, allocation-light Symphonia decode probe used to verify
/// that a downloaded file is genuine, complete, decodable audio.
#[derive(Debug, Clone)]
pub struct AudioProbe {
    pub container: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub decoded_frames: u64,
    pub expected_frames: Option<u64>,
    pub packets: u64,
    pub failed_packets: u64,
    pub truncated: bool,
    pub duration_seconds: f32,
}

/// Decode every packet without retaining samples, counting frames and errors.
/// Unlike the conversion path, this does not silently ignore decoder failures.
pub fn probe_audio(path: &Path) -> Result<AudioProbe> {
    use std::io::{Read, Seek, SeekFrom};
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let mut file = File::open(path)?;
    let container = {
        let mut head = [0u8; 16];
        let n = file.read(&mut head).unwrap_or(0);
        detect_container(&head[..n]).to_string()
    };
    file.seek(SeekFrom::Start(0))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let hint = Hint::new();
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("unsupported audio container: {e}"))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .cloned()
        .ok_or_else(|| anyhow!("no default audio track"))?;
    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    let mut channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(1);
    let expected_frames = track.codec_params.n_frames.filter(|n| *n > 0);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow!("unsupported audio codec: {e}"))?;

    let mut decoded_frames = 0u64;
    let mut packets = 0u64;
    let mut failed_packets = 0u64;
    let mut truncated = false;
    let mut last_error: Option<String> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(ref e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::Interrupted
                ) =>
            {
                // Symphonia's format readers signal normal end-of-stream with
                // UnexpectedEof; Interrupted is retried by reading again.
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                truncated = true;
                last_error = Some("decoder reset required".into());
                break;
            }
            Err(err) => {
                truncated = true;
                last_error = Some(err.to_string());
                break;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        packets += 1;
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                sample_rate = spec.rate;
                channels = spec.channels.count().max(1);
                decoded_frames += decoded.frames() as u64;
            }
            Err(SymphoniaError::ResetRequired) => {
                failed_packets += 1;
                truncated = true;
                last_error = Some("decoder reset required".into());
                break;
            }
            Err(err) => {
                failed_packets += 1;
                last_error = Some(err.to_string());
                if failed_packets > 64 {
                    truncated = true;
                    break;
                }
            }
        }
    }

    if sample_rate == 0 {
        return Err(anyhow!(
            "unknown sample rate{}",
            last_error
                .as_deref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default()
        ));
    }
    if let Some(expected) = expected_frames {
        let tolerance = (sample_rate as u64 / 2).max(2048);
        if decoded_frames + tolerance < expected {
            truncated = true;
        }
    }
    let duration_seconds = decoded_frames as f64 / sample_rate as f64;
    Ok(AudioProbe {
        container,
        sample_rate,
        channels,
        decoded_frames,
        expected_frames,
        packets,
        failed_packets,
        truncated,
        duration_seconds: duration_seconds as f32,
    })
}

fn detect_container(head: &[u8]) -> &'static str {
    let trimmed: &[u8] = {
        let mut i = 0;
        while i < head.len() && head[i].is_ascii_whitespace() {
            i += 1;
        }
        &head[i..]
    };
    if trimmed.starts_with(b"ID3")
        || (trimmed.len() >= 2 && trimmed[0] == 0xFF && (trimmed[1] & 0xE0) == 0xE0)
    {
        return "mp3";
    }
    if trimmed.len() >= 8 && &trimmed[4..8] == b"ftyp" {
        return "mp4";
    }
    if trimmed.len() >= 4 && trimmed[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return "webm";
    }
    if trimmed.starts_with(b"OggS") {
        return "ogg";
    }
    if trimmed.starts_with(b"fLaC") {
        return "flac";
    }
    if trimmed.len() >= 12 && &trimmed[0..4] == b"RIFF" && &trimmed[8..12] == b"WAVE" {
        return "wav";
    }
    "audio"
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
    let params_channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(1);
    let capacity_hint = track
        .codec_params
        .n_frames
        .and_then(|n| usize::try_from(n).ok())
        .and_then(|n| n.checked_mul(params_channels.max(1)))
        .map(|n| n.min(16_000_000))
        .unwrap_or(0);
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut samples = Vec::with_capacity(capacity_hint);
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut buf_rate = 0u32;
    let mut buf_channels = 0usize;
    let mut buf_frames = 0usize;
    // Container metadata and decoder output can disagree (for example an AAC
    // stream whose sample entry says mono while the decoder emits stereo).
    // Always trust the decoded signal specification for interleaving and
    // resampling, otherwise the output is duplicated and plays at the wrong
    // speed. Both values are updated from the first successfully decoded frame.
    let mut actual_rate = sample_rate;
    let mut actual_channels = params_channels.max(1);

    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        actual_rate = spec.rate;
        actual_channels = channels;
        let max_frames = decoded.capacity() as u64;
        let frames_needed = usize::try_from(max_frames).unwrap_or(usize::MAX);
        if sample_buf.is_none()
            || buf_rate != spec.rate
            || buf_channels != channels
            || buf_frames < frames_needed
        {
            sample_buf = Some(SampleBuffer::<f32>::new(max_frames, spec));
            buf_rate = spec.rate;
            buf_channels = channels;
            buf_frames = frames_needed;
        }
        let sample_buf = sample_buf.as_mut().expect("sample buffer initialized");
        sample_buf.copy_interleaved_ref(decoded);
        samples.extend_from_slice(sample_buf.samples());
    }
    if samples.is_empty() {
        return Err(anyhow!("no audio samples decoded"));
    }
    // Source sample count can have trailing incomplete frames; trim.
    let frames = samples.len() / actual_channels;
    samples.truncate(frames * actual_channels);
    Ok(NativeDecoded {
        samples,
        sample_rate: actual_rate,
        channels: actual_channels,
    })
}

fn into_stereo_interleaved(input: Vec<f32>, channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    if channels == 2 {
        return input;
    }
    if channels == 1 {
        let frames = input.len();
        let mut out = Vec::with_capacity(frames * 2);
        for sample in input {
            out.push(sample);
            out.push(sample);
        }
        return out;
    }
    let frames = input.len() / channels;
    let mut out = Vec::with_capacity(frames * 2);
    for frame in 0..frames {
        let base = frame * channels;
        out.push(input[base]);
        out.push(input[base + 1]);
    }
    out
}

pub fn to_stereo_interleaved(input: &[f32], channels: usize) -> Vec<f32> {
    into_stereo_interleaved(input.to_vec(), channels)
}

pub fn stereo_to_mono(stereo: &[f32]) -> Vec<f32> {
    stereo
        .as_chunks::<2>()
        .0
        .iter()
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
    let mut input_chunk: Vec<Vec<f32>> = vec![vec![0.0; chunk_size]; channels];
    let mut output_chunk = rubato::Resampler::output_buffer_allocate(&resampler, false);
    let mut output_planar: Vec<Vec<f32>> = vec![Vec::new(); channels];
    let mut pos = 0usize;
    while pos + chunk_size <= frames {
        for ch in 0..channels {
            input_chunk[ch].copy_from_slice(&planar[ch][pos..pos + chunk_size]);
        }
        let (_, produced) = rubato::Resampler::process_into_buffer(
            &mut resampler,
            &input_chunk,
            &mut output_chunk,
            None,
        )
        .map_err(|e| anyhow!("resample: {e}"))?;
        for ch in 0..channels {
            output_planar[ch].extend_from_slice(&output_chunk[ch][..produced]);
        }
        pos += chunk_size;
    }
    // Process final padded chunk if needed.
    if pos < frames {
        let remaining = frames - pos;
        for ch in 0..channels {
            input_chunk[ch].fill(0.0);
            input_chunk[ch][..remaining].copy_from_slice(&planar[ch][pos..]);
        }
        let (_, produced) = rubato::Resampler::process_into_buffer(
            &mut resampler,
            &input_chunk,
            &mut output_chunk,
            None,
        )
        .map_err(|e| anyhow!("resample tail: {e}"))?;
        let wanted = ((remaining as f64 * ratio).ceil() as usize).min(produced);
        for ch in 0..channels {
            output_planar[ch].extend_from_slice(&output_chunk[ch][..wanted]);
        }
    }

    let expected = ((frames as f64 * ratio).round() as usize).max(1);
    let out_frames = output_planar
        .first()
        .map(|x| x.len())
        .unwrap_or(0)
        .min(expected.max(1));
    let mut out = Vec::with_capacity(out_frames * channels);
    for frame in 0..out_frames {
        for ch in output_planar.iter().take(channels) {
            out.push(ch.get(frame).copied().unwrap_or(0.0).clamp(-1.0, 1.0));
        }
    }
    Ok(out)
}

/// Simple bounded 16 kHz mono resampling for fingerprinting. Shazam recognition is robust to
/// linear interpolation; output encoding uses rubato above.
pub fn samples_16k_mono(stereo_44k: &[f32]) -> Vec<f32> {
    let frames = stereo_44k.len() / 2;
    let mono_at = |idx: usize| -> f32 {
        if idx >= frames {
            return 0.0;
        }
        let base = idx * 2;
        ((stereo_44k[base] + stereo_44k[base + 1]) * 0.5).clamp(-1.0, 1.0)
    };
    let ratio = TARGET_SAMPLE_RATE as f32 / 16_000.0;
    let out_len = (frames as f32 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f32 * ratio;
        let idx = src.floor() as usize;
        let frac = src - idx as f32;
        let a = mono_at(idx);
        let b = if idx + 1 < frames {
            mono_at(idx + 1)
        } else {
            a
        };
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

    let frames_per_chunk = 1152;
    let samples_per_chunk = frames_per_chunk * TARGET_CHANNELS;
    let mut encoded = Vec::new();
    let mut input = Vec::<i16>::with_capacity(samples_per_chunk);
    let mut out_buf =
        Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(frames_per_chunk));
    for chunk in stereo_44k.chunks(samples_per_chunk) {
        input.clear();
        input.extend(chunk.iter().map(|x| {
            let clamped = x.clamp(-1.0, 1.0);
            (clamped * i16::MAX as f32).round() as i16
        }));
        if input.len() < samples_per_chunk {
            input.resize(samples_per_chunk, 0);
        }
        out_buf.clear();
        let encoded_size = encoder
            .encode(InterleavedPcm(&input), out_buf.spare_capacity_mut())
            .map_err(|e| anyhow!("LAME encode: {e}"))?;
        unsafe {
            out_buf.set_len(encoded_size);
        }
        encoded.extend_from_slice(&out_buf);
    }
    let mut tail = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(0));
    let flushed = encoder
        .flush::<FlushNoGap>(tail.spare_capacity_mut())
        .map_err(|e| anyhow!("LAME flush: {e}"))?;
    unsafe {
        tail.set_len(flushed);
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

    let pcm_i32 = stereo_44k
        .iter()
        .map(|x| {
            let clamped = x.clamp(-1.0, 1.0);
            ((clamped * i16::MAX as f32).round() as i16) as i32
        })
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
