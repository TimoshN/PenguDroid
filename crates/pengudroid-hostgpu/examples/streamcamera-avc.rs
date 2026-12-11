//! Decode an Annex B H.264 stream with an AUD before each access unit.
use pengudroid_hostgpu::video::streamcamera::{Codec, Decoder};
use std::{io::Write, time::Duration};

fn nals(data: &[u8]) -> impl Iterator<Item = (usize, u8)> + '_ {
    data.windows(4).enumerate().filter_map(|(i, part)| {
        if part[..3] == [0, 0, 1] {
            let start = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            Some((start, part[3] & 31))
        } else {
            None
        }
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [input, width, height, fps, output, rest @ ..] = args.as_slice() else {
        return Err(
            "usage: streamcamera-avc INPUT.h264 WIDTH HEIGHT FPS OUTPUT.i420 [PTS_US.txt]".into(),
        );
    };
    if rest.len() > 1 {
        return Err("expected at most one PTS file".into());
    }
    let fps: u16 = fps.parse()?;
    let input = std::fs::read(input)?;
    let units: Vec<_> = nals(&input)
        .filter(|(_, ty)| *ty == 9)
        .map(|(i, _)| i)
        .collect();
    if units.first() != Some(&0) {
        return Err("input must start with an H.264 access unit delimiter".into());
    }
    // A raw stream has no presentation timestamps. Synthetic timestamps
    // only make sense without frame reordering; supply real PTS for B frames.
    let pts = match rest.first() {
        Some(path) => {
            let values = std::fs::read_to_string(path)?
                .split_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()?;
            if values.len() != units.len() {
                return Err("expected one PTS per access unit in decode order".into());
            }
            Some(values)
        }
        None => None,
    };
    let mut extra = Vec::new();
    let mut entries = nals(&input).peekable();
    while let Some((start, ty)) = entries.next() {
        match ty {
            7 | 8 => extra
                .extend_from_slice(&input[start..entries.peek().map_or(input.len(), |&(i, _)| i)]),
            1..=5 => break,
            _ => {}
        }
    }
    let mut decoder = Decoder::open(Codec::H264, width.parse()?, height.parse()?, fps, &extra)?;
    let mut output = std::io::BufWriter::new(std::fs::File::create(output)?);
    let mut decoded = 0;
    let mut write = |frame: pengudroid_hostgpu::video::streamcamera::Frame| -> std::io::Result<()> {
        if decoded == 0 {
            eprintln!(
                "StreamCamera H.264 first frame {}x{} at {} µs",
                frame.width, frame.height, frame.pts_us
            );
        }
        output.write_all(&frame.i420)?;
        decoded += 1;
        Ok(())
    };
    for (number, (&start, end)) in units
        .iter()
        .zip(units.iter().copied().skip(1).chain([input.len()]))
        .enumerate()
    {
        let unit = &input[start..end];
        decoder.send(
            unit,
            pts.as_ref().map_or_else(
                || number as u64 * 1_000_000 / u64::from(fps),
                |pts| pts[number],
            ),
            nals(unit).any(|(_, ty)| ty == 5),
        )?;
        while let Some(frame) = decoder.receive(Duration::from_millis(40))? {
            write(frame)?;
        }
    }
    decoder.end_of_stream()?;
    while !decoder.is_drained() {
        match decoder.receive(Duration::from_secs(2))? {
            Some(frame) => write(frame)?,
            None if decoder.is_drained() => break,
            None => return Err("timed out draining StreamCamera decoder".into()),
        }
    }
    output.flush()?;
    eprintln!(
        "StreamCamera decoded {decoded}/{} access units",
        units.len()
    );
    if decoded != units.len() {
        return Err("unexpected decoded frame count".into());
    }
    Ok(())
}
