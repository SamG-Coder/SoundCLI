//! WAV files, read and written without help from another program. Whole and
//! fractional samples of any common width, one or many channels, RF64 and the
//! extensible header are understood.
use crate::dsp::Frame;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub float: bool,
    /// Samples per channel.
    pub frames: u64,
    data: u64,
}
fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
/// Read the header only. None means the file is not a WAV this reader knows.
pub fn header(path: &Path) -> Result<Option<Header>> {
    let mut f = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let size = f.metadata()?.len();
    let mut top = [0u8; 12];
    if size < 44 || f.read_exact(&mut top).is_err() || !(&top[..4] == b"RIFF" || &top[..4] == b"RF64") || &top[8..] != b"WAVE" {
        return Ok(None);
    }
    let mut at = 12u64;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut long = None;
    while at + 8 <= size {
        f.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 8];
        f.read_exact(&mut head)?;
        let mut len = u32_at(&head, 4) as u64;
        match &head[..4] {
            b"ds64" => {
                let mut b = vec![0u8; (len as usize).min(28)];
                f.read_exact(&mut b)?;
                if b.len() >= 16 {
                    long = Some(u64::from_le_bytes(b[8..16].try_into().unwrap()));
                }
            }
            b"fmt " => {
                let mut b = vec![0u8; (len as usize).min(40)];
                f.read_exact(&mut b)?;
                if b.len() < 16 {
                    return Ok(None);
                }
                let mut tag = u16_at(&b, 0);
                if tag == 0xFFFE && b.len() >= 26 {
                    tag = u16_at(&b, 24);
                }
                format = Some((tag, u16_at(&b, 2), u32_at(&b, 4), u16_at(&b, 14)));
            }
            b"data" => {
                if len == 0xFFFF_FFFF {
                    len = long.unwrap_or(size - at - 8);
                }
                // A recorder that stopped early leaves a length of zero.
                let left = size - at - 8;
                let len = if len == 0 { left } else { len.min(left) };
                let Some((tag, channels, rate, bits)) = format else { return Ok(None) };
                let known = matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64)) && channels > 0 && rate > 0;
                let step = channels as u64 * bits as u64 / 8;
                return Ok(known.then(|| Header { rate, channels, bits, float: tag == 3, frames: len / step, data: at + 8 }));
            }
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    Ok(None)
}
/// Samples from..from+count as stereo pairs. One channel is repeated. More
/// than two are folded down by the caller's decoder instead.
pub fn frames(path: &Path, h: &Header, from: u64, count: u64) -> Result<Vec<Frame>> {
    ensure!(h.channels <= 2, "This reader handles one or two channels");
    let from = from.min(h.frames);
    let count = count.min(h.frames - from) as usize;
    let width = h.bits as usize / 8;
    let step = width * h.channels as usize;
    let mut raw = vec![0u8; count * step];
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(h.data + from * step as u64))?;
    f.read_exact(&mut raw).context("The WAV file ends early")?;
    let one = |b: &[u8]| -> f32 {
        match (h.float, width) {
            (false, 1) => (b[0] as f32 - 128.) / 128.,
            (false, 2) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.,
            (false, 3) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8388608.,
            (false, _) => (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2147483648.) as f32,
            (true, 4) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            (true, _) => f64::from_le_bytes(b[..8].try_into().unwrap()) as f32,
        }
    };
    let mono = h.channels == 1;
    let mut out = vec![[0f32; 2]; count];
    out.par_chunks_mut(65536).zip(raw.par_chunks(65536 * step)).for_each(|(o, r)| {
        for (v, b) in o.iter_mut().zip(r.chunks_exact(step)) {
            let l = one(b);
            *v = [l, if mono { l } else { one(&b[width..]) }];
        }
    });
    if let Some(i) = out.par_iter().position_first(|v| !(v[0].is_finite() && v[1].is_finite())) {
        bail!("Sample {} is not a number", from as usize + i);
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    /// Sixteen bits with triangular dither.
    Bits16,
    Bits24,
    /// Thirty-two bit floating point. Nothing is clipped or rounded.
    Float,
}
impl Width {
    fn bytes(self) -> usize {
        match self {
            Width::Bits16 => 2,
            Width::Bits24 => 3,
            Width::Float => 4,
        }
    }
}
fn top(rate: u32, channels: u16, width: Width, data: u32) -> Vec<u8> {
    let step = channels as u32 * width.bytes() as u32;
    let mut h = Vec::with_capacity(44);
    h.extend(b"RIFF");
    h.extend((36 + data + (data & 1)).to_le_bytes());
    h.extend(b"WAVEfmt ");
    h.extend(16u32.to_le_bytes());
    h.extend((if width == Width::Float { 3u16 } else { 1 }).to_le_bytes());
    h.extend(channels.to_le_bytes());
    h.extend(rate.to_le_bytes());
    h.extend((rate * step).to_le_bytes());
    h.extend((step as u16).to_le_bytes());
    h.extend((width.bytes() as u16 * 8).to_le_bytes());
    h.extend(b"data");
    h.extend(data.to_le_bytes());
    h
}
/// Write stereo, or only the left channel when `channels` is one.
pub fn write(path: &Path, x: &[Frame], rate: u32, channels: usize, width: Width) -> Result<()> {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let bytes = x.len() as u64 * channels as u64 * width.bytes() as u64;
    ensure!(bytes < u32::MAX as u64 - 64, "The sound is too long for one WAV file. Choose flac or fewer bits");
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path).with_context(|| format!("Cannot create {}", path.display()))?);
    out.write_all(&top(rate, channels as u16, width, bytes as u32))?;
    let mut seed = 0x9E37_79B9u32;
    let mut dice = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f64 / u32::MAX as f64 - 0.5
    };
    // Sound that already sits on sixteen bit steps is copied without dither.
    let exact = width == Width::Bits16 && x.par_iter().all(|v| v.iter().all(|s| (s * 32768.).fract() == 0.));
    let mut block = Vec::with_capacity(1 << 16);
    for v in x {
        for s in &v[..channels] {
            match width {
                Width::Float => block.extend(s.to_le_bytes()),
                Width::Bits24 => block.extend(&((*s as f64 * 8388608.).round().clamp(-8388608., 8388607.) as i32).to_le_bytes()[..3]),
                Width::Bits16 => {
                    // Digital silence stays silent instead of turning to hiss.
                    let noise = if exact || *s == 0. { 0. } else { dice() + dice() };
                    block.extend(((*s as f64 * 32768. + noise).round().clamp(-32768., 32767.) as i16).to_le_bytes());
                }
            }
        }
        if block.len() >= 1 << 16 {
            out.write_all(&block)?;
            block.clear();
        }
    }
    out.write_all(&block)?;
    if bytes & 1 == 1 {
        out.write_all(&[0])?;
    }
    out.flush()?;
    Ok(())
}

/// A WAV file that grows while sound comes in, in floating point, so nothing is
/// rounded or clipped.
pub struct Growing {
    out: BufWriter<File>,
    rate: u32,
    channels: u16,
    bytes: u64,
}
impl Growing {
    /// The file must be new.
    pub fn create(path: &Path, rate: u32, channels: usize) -> Result<Self> {
        let file = File::create_new(path).with_context(|| format!("Cannot create {}", path.display()))?;
        let mut g = Self { out: BufWriter::with_capacity(1 << 16, file), rate, channels: channels as u16, bytes: 0 };
        g.out.write_all(&top(rate, g.channels, Width::Float, 0))?;
        g.out.flush()?;
        Ok(g)
    }
    /// Samples of all channels, one after the other.
    pub fn push(&mut self, values: &[f32]) -> Result<()> {
        ensure!(self.bytes + 4 * (values.len() as u64) < u32::MAX as u64 - 64, "The recording reached the largest size of a WAV file");
        for v in values {
            self.out.write_all(&v.to_le_bytes())?;
        }
        self.bytes += 4 * values.len() as u64;
        Ok(())
    }
    /// Bring the length in the header up to date. Everything before this moment
    /// survives a crash.
    pub fn settle(&mut self) -> Result<()> {
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&top(self.rate, self.channels, Width::Float, self.bytes as u32))?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(())
    }
    pub fn frames(&self) -> u64 {
        self.bytes / 4 / self.channels as u64
    }
    pub fn finish(mut self) -> Result<()> {
        self.settle()?;
        self.out.get_ref().sync_all()?;
        Ok(())
    }
}
/// Correct the header of a growing file whose program ended without finishing.
pub fn mend(path: &Path) -> Result<Option<Header>> {
    let Some(h) = header(path)?.filter(|h| h.data == 44 && h.float && h.bits == 32) else { return Ok(None) };
    let step = 4 * h.channels as u64;
    let data = (std::fs::metadata(path)?.len() - 44) / step * step;
    let mut f = File::options().write(true).open(path)?;
    f.set_len(44 + data)?;
    f.write_all(&top(h.rate, h.channels, Width::Float, data as u32))?;
    f.sync_all()?;
    header(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_width_returns_what_was_written() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let x: Vec<Frame> = (0..5001).map(|i| [(i as f32 * 0.05).sin() * 0.7, (i as f32 * 0.031).cos() * 0.4]).collect();
        for (w, tolerance) in [(Width::Bits16, 5e-5), (Width::Bits24, 2e-7), (Width::Float, 0.)] {
            for channels in [1, 2] {
                let p = dir.path().join(format!("{w:?}{channels}.wav"));
                write(&p, &x, 44100, channels, w)?;
                let h = header(&p)?.unwrap();
                assert_eq!((h.rate, h.channels as usize, h.frames, h.float), (44100, channels, 5001, w == Width::Float));
                let y = frames(&p, &h, 0, u64::MAX)?;
                for (a, b) in x.iter().zip(&y) {
                    assert!((a[0] - b[0]).abs() <= tolerance && (channels == 1 && b[1] == b[0] || (a[1] - b[1]).abs() <= tolerance));
                }
                assert_eq!(frames(&p, &h, 4999, 10)?.len(), 2);
            }
        }
        // A second copy at the same width changes nothing.
        for w in [Width::Bits16, Width::Bits24] {
            let read = |p: &Path| frames(p, &header(p).unwrap().unwrap(), 0, u64::MAX).unwrap();
            let first = read(&dir.path().join(format!("{w:?}2.wav")));
            write(&dir.path().join("again.wav"), &first, 44100, 2, w)?;
            assert_eq!(first, read(&dir.path().join("again.wav")));
        }
        std::fs::write(dir.path().join("no.wav"), vec![7u8; 100])?;
        assert!(header(&dir.path().join("no.wav"))?.is_none());
        Ok(())
    }
    #[test]
    fn a_growing_file_is_whole_at_any_moment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("take.wav");
        let x: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.02).sin() * 1.5).collect();
        let mut g = Growing::create(&p, 48000, 2)?;
        assert!(Growing::create(&p, 48000, 2).is_err());
        g.push(&x[..4000])?;
        g.settle()?;
        assert_eq!(header(&p)?.unwrap().frames, 2000);
        g.push(&x[4000..])?;
        // The program dies here, with the last part on the disk but not in the header.
        g.out.flush()?;
        drop(g);
        assert_eq!(header(&p)?.unwrap().frames, 2000);
        let h = mend(&p)?.unwrap();
        assert_eq!(h.frames, 4800);
        let y = frames(&p, &h, 0, u64::MAX)?;
        assert!(y.iter().flatten().zip(&x).all(|(a, b)| a == b));
        Ok(())
    }
}
