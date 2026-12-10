//! Port of `libs/terminal/src/terminal_status.cpp`.
//!
//! Three padded ASCII rows. Shortcuts are compacted as whole groups to fit.

#[derive(Clone, Debug, Default)]
pub struct StatusBar {
    pub progress: Vec<u8>,
    pub compact_progress: Vec<u8>,
    pub error: Vec<u8>,
    pub view: Vec<u8>,
    pub network: Vec<u8>,
    pub fps: Vec<u8>,
    pub control: bool,
    pub command_mode: bool,
}

fn clip(text: &[u8], width: usize) -> Vec<u8> {
    if text.len() <= width {
        return text.to_vec();
    }
    if width > 3 {
        let mut out = text[..width - 3].to_vec();
        out.extend_from_slice(b"...");
        out
    } else {
        text[..width].to_vec()
    }
}

fn compact(choices: &[&[u8]], width: usize) -> Vec<u8> {
    choices
        .iter()
        .find(|text| text.len() <= width)
        .map_or_else(Vec::new, |text| text.to_vec())
}

fn label(label: &[u8]) -> Vec<u8> {
    let mut text = label.to_vec();
    text.resize(5, b' ');
    text.extend_from_slice(b" | ");
    text
}

fn compact_row(label_text: &[u8], choices: &[&[u8]], width: usize) -> Vec<u8> {
    let prefix = if width >= 12 {
        label(label_text)
    } else {
        Vec::new()
    };
    let mut line = prefix;
    line.extend_from_slice(&compact(choices, width.saturating_sub(line.len())));
    line
}

fn columns(label_text: &[u8], cells: &[&[u8]], width: usize, count: usize) -> Vec<u8> {
    let mut line = label(label_text);
    let content = width - line.len() - (count - 1) * 3;
    for (index, cell) in cells.iter().enumerate() {
        let start = 8 + index * content / count + index * 3;
        if index != 0 {
            line.resize(start - 3, b' ');
            line.extend_from_slice(b" | ");
        }
        line.extend_from_slice(cell);
    }
    line
}

pub fn status_lines(bar: &StatusBar, columns_count: i32) -> Vec<Vec<u8>> {
    let width = columns_count.clamp(1, 240) as usize;
    let margin = usize::from(width >= 20);
    let inner = width - 2 * margin;
    let mode: &[u8] = if bar.command_mode {
        if bar.control {
            if inner < 36 {
                b"LOCAL PAUSED"
            } else {
                b"LOCAL / CONTROL PAUSED"
            }
        } else if inner < 36 {
            b"LOCAL READ"
        } else {
            b"LOCAL / READ ONLY"
        }
    } else if bar.control {
        b"CONTROL"
    } else {
        b"READ ONLY"
    };
    let progress = if bar.error.is_empty() {
        bar.progress.clone()
    } else {
        let mut text = b"Error: ".to_vec();
        text.extend_from_slice(&bar.error);
        text
    };
    let mut left = mode.to_vec();
    left.extend_from_slice(b" | ");
    left.extend_from_slice(&progress);
    let mut metrics = bar.fps.clone();
    if !bar.network.is_empty() {
        if !metrics.is_empty() {
            metrics.extend_from_slice(b" | ");
        }
        metrics.extend_from_slice(&bar.network);
    }
    let mut right = bar.view.clone();
    if !metrics.is_empty() {
        right.extend_from_slice(b" | ");
        right.extend_from_slice(&metrics);
    }
    if left.len() + right.len() + 2 > inner {
        right = metrics.clone();
    }
    if left.len() + right.len() + 2 > inner && bar.error.is_empty() {
        left = mode.to_vec();
        left.extend_from_slice(b" | ");
        left.extend_from_slice(&bar.compact_progress);
    }
    if left.len() + right.len() + 2 > inner {
        right = bar.fps.clone();
    }
    if left.len() + right.len() + 2 > inner {
        right.clear();
    }
    let mut status = clip(&left, inner);
    if !right.is_empty() {
        status.resize(inner.saturating_sub(right.len()), b' ');
        status.extend_from_slice(&right);
    }

    let keys;
    let view;
    if inner >= 63 {
        let count = if inner >= 99 {
            4
        } else if inner >= 89 {
            3
        } else {
            2
        };
        if bar.command_mode {
            let choices: &[&[u8]] = match count {
                4 => &[
                    b"<Esc/Ctrl+C> Return",
                    b"<c> Toggle control",
                    b"<q> Quit",
                    b"<mouse> Set anchor",
                ],
                3 => &[b"<Esc/Ctrl+C> Return", b"<c> Toggle control", b"<q> Quit"],
                _ => &[b"<Esc/Ctrl+C> Return", b"<c> Toggle; <q> Quit"],
            };
            keys = columns(b"LOCAL", choices, inner, count);
        } else if bar.control {
            keys = columns(
                b"KEYS",
                &[b"<Ctrl+]> Commands", b"Input -> remote"],
                inner,
                count,
            );
        } else {
            let choices: &[&[u8]] = match count {
                4 => &[
                    b"<c> Control",
                    b"<q> Quit",
                    b"<Ctrl+]> Commands",
                    b"<click> Detail",
                ],
                3 => &[
                    b"<c> Control; <q> Quit",
                    b"<Ctrl+]> Commands",
                    b"<click> Detail",
                ],
                _ => &[b"<c> Control; <q> Quit", b"<Ctrl+]> Commands"],
            };
            keys = columns(b"KEYS", choices, inner, count);
        }
        if bar.control && !bar.command_mode {
            view = columns(b"THEN", &[b"<c> Toggle control", b"<q> Quit"], inner, count);
        } else {
            let zoom: &[u8] = if bar.command_mode {
                b"<+/-> Zoom at mouse"
            } else {
                b"<+/wheel/-> Zoom at mouse"
            };
            let choices: &[&[u8]] = match count {
                4 => &[
                    b"<+/-> Zoom at mouse",
                    if bar.command_mode {
                        b"<=> Zoom in"
                    } else {
                        b"<wheel> Zoom"
                    },
                    b"<arrows/ijkl> Pan",
                    b"<f> Full view",
                ],
                3 => &[zoom, b"<arrows/ijkl> Pan", b"<f> Full view"],
                _ => &[zoom, b"<arrows> Pan; <f> Full"],
            };
            view = columns(b"VIEW", choices, inner, count);
        }
    } else {
        if bar.command_mode {
            keys = compact_row(
                b"LOCAL",
                &[
                    b"<Esc> Return | <c> Toggle | <q> Quit",
                    b"<Esc> Return | <q> Quit",
                    b"<Esc> Back <q> Quit",
                    b"<q> Quit",
                    b"<q>",
                    b"q",
                ],
                inner,
            );
        } else if bar.control {
            keys = compact_row(
                b"KEYS",
                &[
                    b"<Ctrl+]> Commands | Input -> remote",
                    b"<Ctrl+]> Commands",
                    b"<Ctrl+]> Menu",
                    b"<Ctrl+]>",
                ],
                inner,
            );
        } else {
            keys = compact_row(
                b"KEYS",
                &[
                    b"<c> Control | <q> Quit | <Ctrl+]> Commands",
                    b"<c> Control | <q> Quit",
                    b"<c> Ctrl <q> Quit",
                    b"<q> Quit",
                    b"<q>",
                    b"q",
                ],
                inner,
            );
        }
        if bar.control && !bar.command_mode {
            view = compact_row(
                b"THEN",
                &[
                    b"<c> Toggle control | <q> Quit",
                    b"<c> Toggle; <q> Quit",
                    b"<c> / <q>",
                    b"<q>",
                    b"q",
                ],
                inner,
            );
        } else if bar.command_mode {
            view = compact_row(
                b"VIEW",
                &[
                    b"<+/-> Zoom at mouse | <arrows> Pan | <f> Full",
                    b"<+/-> Zoom at mouse | <f> Full",
                    b"<+/-> Zoom | <f> Full",
                    b"<+/-> | <f>",
                    b"<+/->",
                    b"+",
                ],
                inner,
            );
        } else {
            view = compact_row(
                b"VIEW",
                &[
                    b"<+/wheel/-> Zoom at mouse | <arrows> Pan | <f> Full",
                    b"<+/wheel/-> Zoom at mouse | <f> Full",
                    b"<+/wheel/-> Zoom | <f> Full",
                    b"<+/-> Zoom | <f> Full",
                    b"<+/-> | <f>",
                    b"<+/->",
                    b"+",
                ],
                inner,
            );
        }
    }
    let mut lines = vec![status, keys, view];
    for line in &mut lines {
        line.splice(0..0, std::iter::repeat(b' ').take(margin));
        line.resize(width, b' ');
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> StatusBar {
        StatusBar {
            progress: b"Connected".to_vec(),
            compact_progress: b"Conn".to_vec(),
            fps: b"60 fps".to_vec(),
            view: b"1.0x".to_vec(),
            ..StatusBar::default()
        }
    }

    #[test]
    fn pads_every_line_to_the_requested_width() {
        for width in [1, 2, 10, 19, 20, 40, 62, 63, 88, 89, 98, 99, 120, 240] {
            let lines = status_lines(&bar(), width);
            assert_eq!(lines.len(), 3);
            for line in lines {
                assert_eq!(line.len(), width as usize);
            }
        }
    }

    #[test]
    fn clips_long_status_text_with_an_ellipsis() {
        let mut bar = bar();
        bar.progress = vec![b'x'; 100];
        bar.compact_progress = vec![b'x'; 100];
        let lines = status_lines(&bar, 40);
        assert!(lines[0][1..].starts_with(b"READ ONLY | x"));
        assert!(lines[0].windows(3).any(|window| window == b"..."));
    }

    #[test]
    fn reports_errors_instead_of_progress() {
        let mut bar = bar();
        bar.error = b"denied".to_vec();
        let lines = status_lines(&bar, 80);
        assert!(lines[0]
            .windows(13)
            .any(|window| window == b"Error: denied"));
    }

    #[test]
    fn shows_the_command_mode_labels() {
        let mut bar = bar();
        bar.command_mode = true;
        bar.control = true;
        let lines = status_lines(&bar, 30);
        assert!(lines[0][1..].starts_with(b"LOCAL PAUSED | "));
        let lines = status_lines(&bar, 120);
        assert!(lines[0][1..].starts_with(b"LOCAL / CONTROL PAUSED | "));
        assert!(lines[1].windows(5).any(|window| window == b"LOCAL"));
    }

    #[test]
    fn compacts_shortcut_groups() {
        let lines = status_lines(&bar(), 62);
        assert!(lines[1][1..].starts_with(b"KEYS  | "));
        let lines = status_lines(&bar(), 20);
        assert!(lines[1][1..].starts_with(b"KEYS  | "));
        let lines = status_lines(&bar(), 12);
        assert!(lines[1].starts_with(b"KEYS  | <q>"));
    }
}
