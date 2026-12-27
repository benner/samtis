use std::io;
use std::sync::OnceLock;

#[derive(Default)]
pub struct FirstSize(OnceLock<u64>);

impl FirstSize {
    pub fn check(&self, found: u64) -> io::Result<u64> {
        let first = *self.0.get_or_init(|| found);
        if found == first {
            Ok(found)
        } else {
            let error = format!("it has {found} bytes now, but had {first} bytes at the start");
            Err(io::Error::other(error))
        }
    }
}
