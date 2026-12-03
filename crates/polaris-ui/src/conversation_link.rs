pub(crate) fn parse(url: &str) -> Option<String> {
    let uuid = url.strip_prefix("polaris://conversation/")?;
    if uuid.len() != 36
        || !uuid.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    Some(uuid.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::parse;

    const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

    #[test]
    fn accepts_hyphenated_uuid_and_normalizes_hex_case() {
        assert_eq!(
            parse(&format!("polaris://conversation/{UUID}")).as_deref(),
            Some(UUID)
        );
        assert_eq!(
            parse(&format!(
                "polaris://conversation/{}",
                UUID.to_ascii_uppercase()
            ))
            .as_deref(),
            Some(UUID)
        );
    }

    #[test]
    fn rejects_other_routes_and_url_components() {
        for url in [
            format!("https://conversation/{UUID}"),
            format!("polaris://app/{UUID}"),
            format!("polaris:/conversation/{UUID}"),
            format!("polaris://conversation:123/{UUID}"),
            format!("polaris://user:secret@conversation/{UUID}"),
            format!("polaris://conversation/{UUID}?token=secret"),
            format!("polaris://conversation/{UUID}?"),
            format!("polaris://conversation/{UUID}#"),
            format!("polaris://conversation/{UUID}/"),
            format!("polaris://conversation//{UUID}"),
            format!("polaris://conversation/extra/../{UUID}"),
        ] {
            assert_eq!(parse(&url), None, "{url}");
        }
    }

    #[test]
    fn rejects_malformed_uuid_segments() {
        for segment in [
            "",
            "550e8400e29b41d4a716446655440000",
            "550e8400_e29b-41d4-a716-446655440000",
            "550e8400-e29b-41d4-a716-44665544000g",
            "550e8400-e29b-41d4-a716-44665544000%30",
            "{550e8400-e29b-41d4-a716-446655440000}",
        ] {
            assert_eq!(
                parse(&format!("polaris://conversation/{segment}")),
                None,
                "{segment}"
            );
        }
    }
}
