use std::io::{BufRead, BufReader, Read, Write};

const LONGEST_LINE: u64 = 1000;

pub(crate) fn forward(name: &str, input: impl Read, output: &mut dyn Write) {
    let mut input = BufReader::new(input);
    loop {
        let mut line = Vec::new();
        let length = input
            .by_ref()
            .take(LONGEST_LINE)
            .read_until(b'\n', &mut line);
        if !length.is_ok_and(|length| length > 0) {
            return;
        }
        let text = printable(&line);
        let _ = writeln!(output, "{name}: {}", text.trim_end());
    }
}

pub(crate) fn printable(text: &[u8]) -> String {
    let clean = |character: char| {
        if character.is_control() {
            ' '
        } else {
            character
        }
    };
    String::from_utf8_lossy(text).chars().map(clean).collect()
}
