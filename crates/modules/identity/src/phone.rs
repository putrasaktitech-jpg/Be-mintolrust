use shared::{AppError, AppResult};

/// Menormalkan nomor HP Indonesia ke format E.164 (`+628...`).
/// Menerima format umum seperti `0812-3456-7890`, `6281234567890`, atau `+62 812 3456 7890`.
pub fn normalize_indonesian_phone(raw: &str) -> AppResult<String> {
    let digits_and_plus: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();

    let national = if let Some(rest) = digits_and_plus.strip_prefix("+62") {
        rest
    } else if let Some(rest) = digits_and_plus.strip_prefix("62") {
        rest
    } else if let Some(rest) = digits_and_plus.strip_prefix('0') {
        rest
    } else {
        return Err(AppError::Validation(
            "Nomor HP harus diawali 08, 628, atau +628.".to_owned(),
        ));
    };

    if !national.starts_with('8') || !national.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::Validation(
            "Format nomor HP Indonesia tidak valid.".to_owned(),
        ));
    }

    if !(9..=13).contains(&national.len()) {
        return Err(AppError::Validation(
            "Panjang nomor HP harus 10 sampai 14 digit.".to_owned(),
        ));
    }

    Ok(format!("+62{national}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_indonesian_formats() {
        assert_eq!(
            normalize_indonesian_phone("0812-3456-7890").unwrap(),
            "+6281234567890"
        );
        assert_eq!(
            normalize_indonesian_phone("6281234567890").unwrap(),
            "+6281234567890"
        );
        assert_eq!(
            normalize_indonesian_phone(" +62 812 3456 7890 ").unwrap(),
            "+6281234567890"
        );
    }

    #[test]
    fn rejects_invalid_phone_numbers() {
        assert!(normalize_indonesian_phone("0211234567").is_err());
        assert!(normalize_indonesian_phone("08123").is_err());
        assert!(normalize_indonesian_phone("+14155551234").is_err());
    }
}
