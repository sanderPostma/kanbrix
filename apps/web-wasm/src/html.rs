//! XSS-safe HTML escaping and UI formatting utilities for `kanbrix-web-wasm`.

pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

pub fn priority_class(priority: &str) -> &'static str {
    match priority {
        "Urgent" | "Critical" => "badge-urgent",
        "High" => "badge-high",
        "Low" => "badge-low",
        _ => "badge-medium",
    }
}

pub fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let mins = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {}s", seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1_024 {
        format!("{:.1} KiB", bytes as f64 / 1_024.0)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xss_payloads() {
        assert_eq!(
            escape_html("<script>alert('xss' & \"1\")</script>"),
            "&lt;script&gt;alert(&#39;xss&#39; &amp; &quot;1&quot;)&lt;/script&gt;"
        );
    }

    #[test]
    fn formats_uptime_and_bytes() {
        assert_eq!(format_uptime(90_060), "1d 1h");
        assert_eq!(format_bytes(1536), "1.5 KiB");
    }
}
