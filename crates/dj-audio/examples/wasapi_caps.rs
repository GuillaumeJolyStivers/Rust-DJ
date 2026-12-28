//! Liste les périodes acceptées par chaque sortie Windows. N'émet aucun son.
#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let names = dj_audio::list_devices().unwrap_or_default();
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let id = d.GetId()?.to_string().unwrap_or_default();
            let name = names.iter().find(|n| n.id.ends_with(&id)).map(|n| n.name.clone());
            println!("\n{}", name.unwrap_or(id));
            let c: IAudioClient3 = d.Activate(CLSCTX_ALL, None)?;
            let mix = c.GetMixFormat()?;
            let f = std::ptr::read_unaligned(mix);
            let (sr, ch) = (f.nSamplesPerSec, f.nChannels);
            let (mut def, mut fund, mut min, mut max) = (0, 0, 0, 0);
            match c.GetSharedModeEnginePeriod(mix, &mut def, &mut fund, &mut min, &mut max) {
                Ok(()) => println!("  partagé {sr} Hz {ch} canaux : défaut {def}, min {min}, max {max}, pas {fund}"),
                Err(e) => println!("  partagé : {e}"),
            }
            let (mut a, mut b) = (0, 0);
            c.GetDevicePeriod(Some(&mut a), Some(&mut b))?;
            println!("  exclusif : période min {:.2} ms", b as f64 / 1e4);
            for sr in [44_100u32, 48_000, 96_000] {
                for (bits, valid) in [(16u16, 16u16), (24, 24), (32, 24), (32, 32)] {
                    let align = 2 * bits / 8;
                    let w = WAVEFORMATEXTENSIBLE {
                        Format: WAVEFORMATEX { wFormatTag: 0xFFFE, nChannels: 2, nSamplesPerSec: sr,
                            nAvgBytesPerSec: sr * align as u32, nBlockAlign: align, wBitsPerSample: bits, cbSize: 22 },
                        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: valid },
                        dwChannelMask: 3, SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
                    };
                    let hr = c.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &w.Format, None);
                    if hr.is_ok() { print!("  {sr}/{bits}({valid})"); }
                }
            }
            println!();
            CoTaskMemFree(Some(mix as *const _));
        }
    }
    Ok(())
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Outil réservé à Windows.");
}
