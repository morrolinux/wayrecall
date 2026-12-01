//! Encodes raw sound (48 kHz, f32, mono) the way the recorder does: IN OUT.

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let samples: Vec<f32> = std::fs::read(&args[1])?
        .as_chunks()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let mut writer = wayrecall_audio::Writer::new()?;
    writer.push(&samples)?;
    Ok(std::fs::write(&args[2], writer.finish()?)?)
}
