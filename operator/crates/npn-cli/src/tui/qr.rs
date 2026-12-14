use qrcode::{Color, EcLevel, QrCode};

/// Renders a Solana address into compact Unicode half-block lines (`▀`, `▄`, `█`, ` `)
/// with the four-module quiet zone expected by standard QR readers.
pub fn render_half_block_qr(data: &str) -> Vec<String> {
    if data.parse::<solana_sdk::pubkey::Pubkey>().is_err() {
        return Vec::new();
    }
    // A screen has no overprinted logo. Level L fits a full address at 80×24.
    let Ok(code) = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L) else {
        return Vec::new();
    };
    let w = code.width();
    let quiet = 4usize;
    let total = w + quiet * 2;
    let is_dark = |x: usize, y: usize| -> bool {
        if x < quiet || y < quiet || x >= w + quiet || y >= w + quiet {
            false
        } else {
            code[(x - quiet, y - quiet)] == Color::Dark
        }
    };

    // Inverted for dark terminal background: white modules are lit blocks (`█`/`▀`/`▄`),
    // dark modules are terminal background (` `), producing a high-contrast white QR box.
    let mut lines = Vec::with_capacity(total.div_ceil(2));
    let mut y = 0;
    while y < total {
        let mut line = String::with_capacity(total * 3);
        for x in 0..total {
            let top_light = !is_dark(x, y);
            let bot_light = if y + 1 < total {
                !is_dark(x, y + 1)
            } else {
                true
            };
            let ch = match (top_light, bot_light) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            line.push(ch);
        }
        lines.push(line);
        y += 2;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_size_address_has_four_white_modules_of_quiet_zone_and_correct_half_blocks() {
        let address = "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk";
        let code = QrCode::with_error_correction_level(address, EcLevel::L).unwrap();
        let size = code.width();
        let lines = render_half_block_qr(address);
        assert!(lines.len() <= 19);
        assert_eq!(lines.len(), (size + 8).div_ceil(2));
        for (row, line) in lines.iter().enumerate() {
            assert_eq!(line.chars().count(), size + 8);
            for (x, c) in line.chars().enumerate() {
                let half = match c {
                    '█' => [true, true],
                    '▀' => [true, false],
                    '▄' => [false, true],
                    ' ' => [false, false],
                    _ => panic!("invalid QR glyph"),
                };
                for (offset, lit) in half.into_iter().enumerate() {
                    let y = row * 2 + offset;
                    let light = x < 4
                        || y < 4
                        || x >= 4 + size
                        || y >= 4 + size
                        || code[(x - 4, y - 4)] == Color::Light;
                    assert_eq!(lit, light);
                }
            }
        }
        assert!(render_half_block_qr("").is_empty());
    }
}
