const CENSOR_TAG: &str = "[KONTAK DISENSOR]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskResult {
    pub body_masked: String,
    pub contact_flagged: bool,
}

/// Menyaring nomor telepon (format Indonesia/internasional), tautan eksternal, dan email
/// sebelum pesan chat disimpan ke database agar mencegah transaksi di luar platform.
#[must_use]
pub fn mask_contacts(input: &str) -> MaskResult {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return MaskResult {
            body_masked: String::new(),
            contact_flagged: false,
        };
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut flagged = false;
    let bytes = trimmed.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if let Some(end) = match_url_span(trimmed, i) {
            out.push_str(CENSOR_TAG);
            flagged = true;
            i = end;
            continue;
        }

        if let Some(end) = match_email_span(trimmed, i) {
            out.push_str(CENSOR_TAG);
            flagged = true;
            i = end;
            continue;
        }

        if let Some(end) = match_phone_span(trimmed, i) {
            out.push_str(CENSOR_TAG);
            flagged = true;
            i = end;
            continue;
        }

        if let Some(ch) = trimmed[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    MaskResult {
        body_masked: out,
        contact_flagged: flagged,
    }
}

fn match_url_span(text: &str, start: usize) -> Option<usize> {
    let slice = &text[start..];
    let lower = slice.to_ascii_lowercase();
    let prefixes = [
        "https://",
        "http://",
        "www.",
        "wa.me/",
        "t.me/",
        "bit.ly/",
        "line.me/",
        "instagram.com/",
        "tiktok.com/",
    ];

    let matched = prefixes.iter().any(|p| lower.starts_with(p));
    if !matched {
        return None;
    }

    if start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    {
        return None;
    }

    let end_rel = slice
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | ')' | ']' | '>' | '"' | '\''))
        .unwrap_or(slice.len());

    Some(start + end_rel)
}

fn match_email_span(text: &str, start: usize) -> Option<usize> {
    if start > 0 && is_email_char(text[..start].chars().next_back()?) {
        return None;
    }

    let slice = &text[start..];
    let mut at_pos = None;
    let mut dot_after_at = false;
    let mut end_rel = 0;

    for (idx, ch) in slice.char_indices() {
        if ch == '@' {
            if idx == 0 || at_pos.is_some() {
                return None;
            }
            at_pos = Some(idx);
            end_rel = idx + ch.len_utf8();
        } else if is_email_char(ch) {
            if at_pos.is_some() && ch == '.' {
                dot_after_at = true;
            }
            end_rel = idx + ch.len_utf8();
        } else {
            break;
        }
    }

    let at = at_pos?;
    if !dot_after_at || end_rel <= at + 3 {
        return None;
    }

    Some(start + end_rel)
}

fn match_phone_span(text: &str, start: usize) -> Option<usize> {
    if start > 0 {
        let prev = text[..start].chars().next_back()?;
        if prev.is_ascii_alphanumeric() {
            return None;
        }
    }

    let slice = &text[start..];
    if !(slice.starts_with('+')
        || slice.starts_with("(+")
        || slice.as_bytes().first().is_some_and(u8::is_ascii_digit))
    {
        return None;
    }

    let mut digits = String::new();
    let mut last_digit_end = 0;

    for (idx, ch) in slice.char_indices() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            last_digit_end = idx + ch.len_utf8();
        } else if matches!(ch, ' ' | '-' | '.' | '(' | ')' | '+') {
            if idx == 0 && !matches!(ch, '+' | '(') {
                return None;
            }
            if matches!(ch, ' ' | '-' | '.') && digits.is_empty() {
                return None;
            }
        } else {
            break;
        }
    }

    if !(9..=15).contains(&digits.len()) {
        return None;
    }

    // Hindari salah deteksi nominal harga Rupiah seperti `150.000.000` jika didahului `Rp` di teks,
    // serta pastikan pola awalan telepon masuk akal (`08`, `62`, `02..07`, atau berawalan `+`).
    let has_plus = slice.starts_with('+') || slice.starts_with("(+");
    let valid_prefix = has_plus
        || digits.starts_with("08")
        || digits.starts_with("628")
        || digits.starts_with("62")
        || digits.starts_with("02")
        || digits.starts_with("03")
        || digits.starts_with("06");

    if !valid_prefix {
        return None;
    }

    Some(start + last_digit_end)
}

fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_indonesian_and_international_phone_numbers() {
        let r1 = mask_contacts("Hubungi WA saya di 0812-3456-7890 ya pak");
        assert!(r1.contact_flagged);
        assert_eq!(
            r1.body_masked,
            "Hubungi WA saya di [KONTAK DISENSOR] ya pak"
        );

        let r2 = mask_contacts("Nomer saya +62 813 9988 7766");
        assert!(r2.contact_flagged);
        assert_eq!(r2.body_masked, "Nomer saya [KONTAK DISENSOR]");

        let r3 = mask_contacts("Chat ke 081234567891 atau (+62) 856.1122.3344");
        assert!(r3.contact_flagged);
        assert_eq!(
            r3.body_masked,
            "Chat ke [KONTAK DISENSOR] atau [KONTAK DISENSOR]"
        );
    }

    #[test]
    fn masks_external_links_and_emails() {
        let r1 = mask_contacts("Klik wa.me/6281234567890 atau https://contoh.id/promo");
        assert!(r1.contact_flagged);
        assert_eq!(
            r1.body_masked,
            "Klik [KONTAK DISENSOR] atau [KONTAK DISENSOR]"
        );

        let r2 = mask_contacts("Kirim ke teknisi.mintol@gmail.com sekarang");
        assert!(r2.contact_flagged);
        assert_eq!(r2.body_masked, "Kirim ke [KONTAK DISENSOR] sekarang");
    }

    #[test]
    fn allows_normal_conversation_and_rupiah_amounts() {
        let r1 =
            mask_contacts("Pak saya sudah di depan pagar, estimasi tambah freon Rp 150.000 ya");
        assert!(!r1.contact_flagged);
        assert_eq!(
            r1.body_masked,
            "Pak saya sudah di depan pagar, estimasi tambah freon Rp 150.000 ya"
        );
    }
}
