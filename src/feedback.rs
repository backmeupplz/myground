//! `myground feedback`: an email to MyGround's developers with the version and system filled in, word for word what
//! the web UI opens (web/src/utils/feedback.ts; both tests pin the same text). Only the app, the system, the CPU and
//! the language go in: never the hostname, an address, the apps, backups, keys or anything about the account.

pub const SUPPORT: &str = "support@borodutch.com";

#[derive(Debug, Default)]
pub struct About {
    /// Where it runs, as the subject names it: CLI or Web.
    pub platform: String,
    pub version: String,
    pub os: String,
    pub device: String,
    pub language: String,
}

#[derive(Debug)]
pub struct Feedback {
    pub subject: String,
    /// Two empty lines to write in, then `--` and the details.
    pub body: String,
    /// `mailto:` with the subject and body, percent-encoded.
    pub url: String,
    /// For when no mail app opens: the address, the subject and the details, to paste into any email.
    pub text: String,
}

pub fn feedback(a: &About) -> Feedback {
    let v = if a.version.is_empty() {
        String::new()
    } else {
        format!(" {}", a.version)
    };
    let subject = format!("MyGround feedback ({}{v})", a.platform);
    let app = format!("MyGround {}{v}", a.platform);
    let details: String = [
        ("App", app.as_str()),
        ("System", &a.os),
        ("Device", &a.device),
        ("Language", &a.language),
    ]
    .iter()
    .filter(|(_, v)| !v.is_empty())
    .map(|(k, v)| format!("{k}: {v}\n"))
    .collect();
    let body = format!("\n\n--\n{details}");
    let url = format!(
        "mailto:{SUPPORT}?subject={}&body={}",
        encode(&subject),
        encode(&body.replace('\n', "\r\n"))
    );
    let text = format!("To: {SUPPORT}\nSubject: {subject}\n\n{details}");
    Feedback {
        subject,
        body,
        url,
        text,
    }
}

/// This machine as the email names it: the OS and its version, the CPU architecture and the locale's language.
pub fn this_machine() -> About {
    let run = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let os = match std::env::consts::OS {
        "macos" => format!(
            "macOS {}",
            run("sw_vers", &["-productVersion"]).unwrap_or_default()
        )
        .trim()
        .to_string(),
        "linux" => std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|r| {
                r.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_string())
            })
            .unwrap_or_else(|| "Linux".into()),
        os => os.into(),
    };
    // en_US.UTF-8 → en-US
    let language = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| {
            std::env::var(k)
                .ok()
                .map(|v| v.split(['.', '@']).next().unwrap_or("").replace('_', "-"))
                .filter(|l| !l.is_empty() && l != "C" && l != "POSIX")
        })
        .unwrap_or_default();
    About {
        platform: "CLI".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        os,
        device: std::env::consts::ARCH.into(),
        language,
    }
}

/// Percent-encodes all but RFC 3986's unreserved characters, as `encodeURIComponent` does and `mailto:` needs.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_email_as_the_web_ui() {
        let a = About {
            platform: "CLI".into(),
            version: "0.1.119".into(),
            os: "Ubuntu 24.04.1 LTS".into(),
            device: "x86_64".into(),
            language: "en-US".into(),
        };
        let f = feedback(&a);
        assert_eq!(f.subject, "MyGround feedback (CLI 0.1.119)");
        assert_eq!(
            f.body,
            "\n\n--\nApp: MyGround CLI 0.1.119\nSystem: Ubuntu 24.04.1 LTS\nDevice: x86_64\nLanguage: en-US\n"
        );
        assert_eq!(
            f.url,
            "mailto:support@borodutch.com?subject=MyGround%20feedback%20%28CLI%200.1.119%29&body=%0D%0A%0D%0A--%0D%0AApp%3A%20MyGround%20CLI%200.1.119%0D%0ASystem%3A%20Ubuntu%2024.04.1%20LTS%0D%0ADevice%3A%20x86_64%0D%0ALanguage%3A%20en-US%0D%0A"
        );
        assert_eq!(
            f.text,
            "To: support@borodutch.com\nSubject: MyGround feedback (CLI 0.1.119)\n\nApp: MyGround CLI 0.1.119\nSystem: Ubuntu 24.04.1 LTS\nDevice: x86_64\nLanguage: en-US\n"
        );
        let web = feedback(&About {
            platform: "Web".into(),
            os: "Firefox 133 on Linux".into(),
            language: "fr".into(),
            ..Default::default()
        });
        assert_eq!(web.subject, "MyGround feedback (Web)");
        assert_eq!(
            web.url,
            "mailto:support@borodutch.com?subject=MyGround%20feedback%20%28Web%29&body=%0D%0A%0D%0A--%0D%0AApp%3A%20MyGround%20Web%0D%0ASystem%3A%20Firefox%20133%20on%20Linux%0D%0ALanguage%3A%20fr%0D%0A"
        );
    }

    #[test]
    fn this_machine_says_only_app_system_cpu_and_language() {
        let f = feedback(&this_machine());
        assert!(
            f.text
                .starts_with("To: support@borodutch.com\nSubject: MyGround feedback (CLI ")
        );
        let keys: Vec<_> = f
            .body
            .lines()
            .skip(3)
            .map(|l| l.split(':').next().unwrap())
            .collect();
        assert!(
            keys.starts_with(&["App", "System", "Device"]) && keys.len() <= 4,
            "{keys:?}"
        );
    }
}
