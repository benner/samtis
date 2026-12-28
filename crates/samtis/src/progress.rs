use std::io::{self, Write};

pub(crate) fn print(name: &str, text: &str) {
    let _ = writeln!(io::stdout(), "{name}: {text}");
}

pub(crate) fn percent_lines(name: &str, action: &str) -> impl FnMut(u64, u64) {
    let mut percent = 0;
    move |done, count| {
        let now = done * 100 / count;
        if now != percent {
            percent = now;
            print(name, &format!("{percent}% is {action}"));
        }
    }
}
