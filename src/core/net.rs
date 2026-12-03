//! Network settings shared by every HTTP request NextIDE makes (SDK and tool downloads,
//! NuGet, updates, AI) and passed on to the tools it starts (npm, dotnet…).
//!
//! Behind a proxy or an antivirus that inspects HTTPS, servers present certificates signed by
//! a company authority: Mozilla's list does not know it ("invalid peer certificate"). The
//! certificates of the system (where IT installs that authority) are therefore the default.

use super::Res;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant};
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig};

/// Which certificate authorities HTTPS servers are checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CertMode {
    /// The certificate store of the operating system (Windows, macOS keychain, Linux CA bundle).
    #[default]
    System,
    /// Mozilla's list, built into NextIDE: ignores what is installed on the machine.
    Builtin,
    /// Mozilla's list plus the certificates of a file chosen by the user.
    Custom,
    /// No verification at all.
    Insecure,
}

impl CertMode {
    pub const ALL: [CertMode; 4] = [CertMode::System, CertMode::Builtin, CertMode::Custom, CertMode::Insecure];

    pub fn id(self) -> &'static str {
        match self {
            CertMode::System => "system",
            CertMode::Builtin => "builtin",
            CertMode::Custom => "custom",
            CertMode::Insecure => "insecure",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.id() == id).unwrap_or_default()
    }

    pub fn title(self) -> &'static str {
        match self {
            CertMode::System => "Certificates of this computer",
            CertMode::Builtin => "Built-in certificates (Mozilla)",
            CertMode::Custom => "Certificate file",
            CertMode::Insecure => "Do not verify certificates",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            CertMode::System => "Trusts what the operating system trusts, including the authority of a company proxy or antivirus installed by IT.",
            CertMode::Builtin => "Ignores the certificates installed on this computer. Fails behind a proxy that inspects HTTPS.",
            CertMode::Custom => "Built-in certificates plus those of a .pem, .crt or .cer file (for example the root certificate of your proxy, exported by IT).",
            CertMode::Insecure => "Accepts any server, including an attacker's: downloads are still checked against their SHA-256 when the source publishes one. Use only to get unblocked.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkSettings {
    pub certs: CertMode,
    /// Used with `CertMode::Custom`.
    pub cert_file: Option<PathBuf>,
    /// Empty: the proxy of the environment (HTTPS_PROXY…, or the Windows settings).
    pub proxy: String,
}

static SETTINGS: RwLock<NetworkSettings> = RwLock::new(NetworkSettings { certs: CertMode::System, cert_file: None, proxy: String::new() });

/// Applies new settings to every request made from now on.
pub fn set(settings: NetworkSettings) {
    *SETTINGS.write().unwrap_or_else(|p| p.into_inner()) = settings;
}

pub fn current() -> NetworkSettings {
    SETTINGS.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Reads the certificates of a PEM file (one or several) or of a single DER (.cer) file.
pub fn load_certificates(path: &Path) -> Res<Vec<Certificate<'static>>> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let certificates: Vec<Certificate<'static>> = ureq::tls::parse_pem(&bytes)
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(certificate)) => Some(certificate),
            _ => None,
        })
        .collect();
    if !certificates.is_empty() {
        return Ok(certificates);
    }
    // A DER certificate starts with a SEQUENCE.
    if bytes.first() == Some(&0x30) {
        return Ok(vec![Certificate::from_der(&bytes).to_owned()]);
    }
    Err(format!("{} contains no certificate (expected PEM or DER).", path.display()))
}

fn tls_config(settings: &NetworkSettings) -> Res<TlsConfig> {
    let builder = TlsConfig::builder();
    Ok(match settings.certs {
        CertMode::System => builder.root_certs(RootCerts::PlatformVerifier),
        CertMode::Builtin => builder.root_certs(RootCerts::WebPki),
        CertMode::Custom => {
            let file = settings.cert_file.as_deref().ok_or("No certificate file is selected in Settings > Network.")?;
            let mut certificates: Vec<Certificate<'static>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|c| Certificate::from_der(c.as_ref())).collect();
            certificates.extend(load_certificates(file)?);
            builder.root_certs(RootCerts::new_with_certs(&certificates))
        }
        CertMode::Insecure => builder.disable_verification(true),
    }
    .build())
}

fn proxy(settings: &NetworkSettings) -> Res<Option<ureq::Proxy>> {
    let value = settings.proxy.trim();
    if value.is_empty() {
        return Ok(ureq::Proxy::try_from_env());
    }
    let value = if value.contains("://") { value.to_string() } else { format!("http://{value}") };
    ureq::Proxy::new(&value).map(Some).map_err(|e| format!("Proxy {value}: {e}"))
}

/// An agent configuration with the certificates and proxy of the settings.
pub fn config_builder() -> Res<ureq::config::ConfigBuilder<ureq::typestate::AgentScope>> {
    let settings = current();
    Ok(ureq::Agent::config_builder().user_agent("NextIDE").tls_config(tls_config(&settings)?).proxy(proxy(&settings)?))
}

/// The agent of downloads and API calls.
pub fn agent() -> Res<ureq::Agent> {
    Ok(config_builder()?.timeout_connect(Some(Duration::from_secs(20))).build().into())
}

/// `url: error`, with what to do when the error is an untrusted certificate.
pub fn describe(url: &str, error: &ureq::Error) -> String {
    let text = error.to_string();
    if is_certificate_error(&text) {
        let advice = match current().certs {
            CertMode::System => "If a proxy or antivirus inspects HTTPS, choose its certificate file in Settings > Network.",
            CertMode::Builtin => "If a proxy or antivirus inspects HTTPS, use the certificates of this computer in Settings > Network.",
            CertMode::Custom => "The selected certificate file does not cover this server: check it in Settings > Network.",
            CertMode::Insecure => "",
        };
        return format!("{url}: the server's certificate is not trusted ({text}). {advice}").trim_end().to_string();
    }
    format!("{url}: {text}")
}

pub fn is_certificate_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["certificate", "unknownissuer", "unknown issuer", "badsignature", "self signed", "self-signed"].iter().any(|k| lower.contains(k))
}

/// Requests `url` with the current settings: "Connected in 120 ms (HTTP 200)" or the error.
pub fn test_connection(url: &str) -> Res<String> {
    let agent: ureq::Agent = config_builder()?.timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build().into();
    let started = Instant::now();
    let response = agent.get(url).call().map_err(|e| describe(url, &e))?;
    Ok(format!("Connected in {} ms (HTTP {})", started.elapsed().as_millis(), response.status().as_u16()))
}

/// What the tools started by NextIDE (npm, node, dotnet…) need to follow the same settings.
pub fn child_environment(env: &mut HashMap<String, String>) {
    let settings = current();
    match settings.certs {
        // Node 22.15+/23.8+ read the system store on request; older versions ignore it.
        CertMode::System => {
            env.insert("NODE_USE_SYSTEM_CA".into(), "1".into());
        }
        CertMode::Custom => {
            if let Some(file) = &settings.cert_file {
                env.insert("NODE_EXTRA_CA_CERTS".into(), file.to_string_lossy().to_string());
            }
        }
        CertMode::Insecure => {
            env.insert("NODE_TLS_REJECT_UNAUTHORIZED".into(), "0".into());
            env.insert("npm_config_strict_ssl".into(), "false".into());
        }
        CertMode::Builtin => {}
    }
    let proxy = settings.proxy.trim();
    if !proxy.is_empty() {
        let proxy = if proxy.contains("://") { proxy.to_string() } else { format!("http://{proxy}") };
        for key in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
            env.insert(key.into(), proxy.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn certificate_files_and_settings() {
        let dir = TempDir::new();
        // PEM with two certificates, a DER file, and a file without certificate.
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS;
        let pem = |der: &[u8]| {
            use std::fmt::Write;
            let encoded = base64_encode(der);
            let mut text = String::from("-----BEGIN CERTIFICATE-----\n");
            for chunk in encoded.as_bytes().chunks(64) {
                let _ = writeln!(text, "{}", std::str::from_utf8(chunk).unwrap());
            }
            text + "-----END CERTIFICATE-----\n"
        };
        let pem_file = dir.file("proxy.pem", &(pem(roots[0].as_ref()) + &pem(roots[1].as_ref())));
        assert_eq!(load_certificates(&pem_file).unwrap().len(), 2);
        let der_file = dir.0.join("proxy.cer");
        std::fs::write(&der_file, roots[2].as_ref()).unwrap();
        assert_eq!(load_certificates(&der_file).unwrap()[0].der(), roots[2].as_ref());
        assert!(load_certificates(&dir.file("notes.txt", "hello")).is_err());

        // Every mode builds a configuration; a custom mode without file says what is missing.
        for certs in CertMode::ALL {
            let settings = NetworkSettings { certs, cert_file: Some(pem_file.clone()), proxy: "proxy.local:3128".into() };
            assert!(tls_config(&settings).is_ok(), "{certs:?}");
            assert_eq!(CertMode::from_id(certs.id()), certs);
        }
        assert!(tls_config(&NetworkSettings { certs: CertMode::Custom, ..Default::default() }).is_err());
        let proxied = proxy(&NetworkSettings { proxy: "proxy.local:3128".into(), ..Default::default() }).unwrap().unwrap();
        assert_eq!((proxied.host(), proxied.port()), ("proxy.local", 3128));

        assert!(is_certificate_error("io: invalid peer certificate: UnknownIssuer"));
        assert!(!is_certificate_error("Connection refused"));
    }

    /// Behind an HTTPS-inspecting proxy whose root certificate is in NEXTIDE_TEST_CA:
    /// Mozilla's list fails, the certificate file and the disabled check succeed.
    #[test]
    #[ignore]
    fn real_proxy_with_its_own_authority() {
        let Some(ca) = std::env::var_os("NEXTIDE_TEST_CA") else { return };
        let url = std::env::var("NEXTIDE_TEST_URL").unwrap_or_else(|_| "https://api.nuget.org/v3/index.json".into());
        let url = url.as_str();
        let run = |certs: CertMode| {
            set(NetworkSettings { certs, cert_file: Some(PathBuf::from(&ca)), proxy: String::new() });
            let result = test_connection(url);
            eprintln!("{certs:?}: {result:?}");
            result
        };
        let builtin = run(CertMode::Builtin).unwrap_err();
        assert!(builtin.contains("not trusted") && builtin.contains("Settings > Network"), "{builtin}");
        assert!(run(CertMode::Custom).is_ok());
        assert!(run(CertMode::Insecure).is_ok());
        let _ = run(CertMode::System); // depends on the machine's store
        set(NetworkSettings::default());
    }

    fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }
}
