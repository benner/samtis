use std::error::Error;
use std::path::Path;
use std::thread;

use md5::Md5;
use samtis_core::BLOCK_SIZE;
use samtis_store::{Folder, SavedImage};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::progress::{percent_lines, print};

const PIECE_SIZE: u64 = 256 * BLOCK_SIZE;
const CHECKSUM_LENGTHS: [usize; 3] = [64, 40, 32];

pub(crate) fn verify(
    folder: &Path,
    names: &[String],
    expected: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    if let Some(expected) = expected {
        let is_hexadecimal = expected.bytes().all(|digit| digit.is_ascii_hexdigit());
        if !is_hexadecimal || !CHECKSUM_LENGTHS.contains(&expected.len()) {
            return Err(format!("{expected}: not a SHA-256, SHA-1 or MD5 checksum").into());
        }
        if names.len() > 1 {
            return Err("--expect works with one name only".into());
        }
    }
    let mut folder = Folder::open_existing(folder)?;
    let mut images = Vec::new();
    for name in names {
        let image = folder.open_saved_image(name)?;
        let count = image.size.div_ceil(BLOCK_SIZE);
        let missing = count - image.files.map.blocks().count() as u64;
        if missing > 0 {
            let text = "blocks are missing, get them with samtis serve first";
            return Err(format!("{name}: {missing} of {count} {text}").into());
        }
        images.push((name, image));
    }
    for (name, image) in images {
        let checksums = checksums(name, &image)?;
        for (kind, checksum) in &checksums {
            print(name, &format!("{kind:<7} {checksum}"));
        }
        let Some(expected) = expected else { continue };
        for (kind, checksum) in &checksums {
            if checksum.eq_ignore_ascii_case(expected) {
                print(name, &format!("{kind} is as expected"));
            } else if checksum.len() == expected.len() {
                return Err(format!("{name}: {kind} differs, expected is {expected}").into());
            }
        }
    }
    Ok(())
}

fn checksums(name: &str, image: &SavedImage) -> Result<[(&'static str, String); 3], String> {
    let (mut sha256, mut sha1, mut md5) = (Sha256::new(), Sha1::new(), Md5::new());
    let mut on_progress = percent_lines(name, "checked");
    let unreadable = |error| format!("{name}: the saved data cannot be read: {error}");
    let mut bytes = vec![0; PIECE_SIZE as usize];
    for start in (0..image.size).step_by(PIECE_SIZE as usize) {
        let length = PIECE_SIZE.min(image.size - start);
        let piece = &mut bytes[..length as usize];
        let read = image.files.data.read(start, piece);
        read.map_err(unreadable)?;
        thread::scope(|scope| {
            scope.spawn(|| sha256.update(&*piece));
            scope.spawn(|| sha1.update(&*piece));
            md5.update(&*piece);
        });
        on_progress(start + length, image.size);
    }
    Ok([
        ("SHA-256", hexadecimal(&sha256.finalize())),
        ("SHA-1", hexadecimal(&sha1.finalize())),
        ("MD5", hexadecimal(&md5.finalize())),
    ])
}

fn hexadecimal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::{env, process};

    use super::*;

    #[test]
    fn data_that_cannot_be_read_gives_no_checksum() {
        let path = env::temp_dir().join(format!("samtis-verify-{}-short", process::id()));
        let mut folder = Folder::open(&path).unwrap();
        let files = folder.open_image("disk.img", "file:///disk.img", 100);
        let files = files.unwrap();
        let data = path.join("data/disk.img.partial");
        let data = File::options().write(true).open(data).unwrap();
        data.set_len(50).unwrap();

        let result = checksums("disk.img", &SavedImage { size: 100, files });
        fs::remove_dir_all(path).unwrap();

        let start = "disk.img: the saved data cannot be read: ";
        assert!(result.unwrap_err().starts_with(start));
    }
}
