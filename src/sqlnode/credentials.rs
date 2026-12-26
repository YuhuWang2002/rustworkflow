use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore};
use serde_json::Value;
use tokio_postgres::{Config, config::SslMode};
use tokio_postgres_rustls::MakeRustlsConnect;

fn string<'a>(data: &'a Value, field: &str, default: Option<&'a str>) -> Result<&'a str, String> {
    let value = match data.get(field) {
        None => default,
        Some(v) => v.as_str(),
    };
    value
        .filter(|s| !s.contains('\0') && (default.is_some() || !s.trim().is_empty()))
        .ok_or_else(|| format!("Invalid Postgres credential field {field}"))
}

fn certs(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Invalid PEM certificate")?;
    if certs.is_empty() {
        return Err("Expected at least one PEM certificate".into());
    }
    Ok(certs)
}

pub(super) fn config(data: &Value) -> Result<(Config, MakeRustlsConnect), String> {
    let host = string(data, "host", None)?;
    if host.starts_with('/') || host.chars().any(char::is_whitespace) {
        return Err("Expected a Postgres hostname or IP address".into());
    }
    let port = match data.get("port") {
        None => 5432,
        Some(port) => port
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .or_else(|| port.as_str()?.parse().ok())
            .filter(|p| *p > 0)
            .ok_or("Invalid Postgres port")?,
    };
    for field in ["sshTunnel", "allowUnauthorizedCerts"] {
        if data.get(field).is_some_and(|v| v != false) {
            return Err(format!(
                "Unsupported {field}. Use a direct connection and a trusted TLS certificate or caCertificate"
            ));
        }
    }
    let ssl = match string(data, "ssl", Some("disable"))? {
        "disable" => SslMode::Disable,
        "allow" => SslMode::Prefer,
        "require" => SslMode::Require,
        _ => return Err("Postgres ssl must be disable, allow or require".into()),
    };
    let mut pg = Config::new();
    pg.host(host)
        .port(port)
        .dbname(string(data, "database", None)?)
        .user(string(data, "user", None)?)
        .password(string(data, "password", Some(""))?)
        .application_name("rustflow-sql")
        .options("-c statement_timeout=60000 -c idle_in_transaction_session_timeout=60000 -c timezone=UTC")
        .ssl_mode(ssl);

    let ca = string(data, "caCertificate", Some(""))?;
    let cert = string(data, "clientCertificate", Some(""))?;
    let key = string(data, "clientPrivateKey", Some(""))?;
    if ssl == SslMode::Disable && !(ca.is_empty() && cert.is_empty() && key.is_empty()) {
        return Err("TLS certificates require ssl=allow or ssl=require".into());
    }
    let mut roots = RootCertStore::empty();
    if !ca.is_empty() {
        for ca_cert in certs(ca)? {
            roots.add(ca_cert).map_err(|_| "Invalid caCertificate")?;
        }
    } else if ssl != SslMode::Disable {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let builder =
        ClientConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| "Invalid TLS protocol settings")?
            .with_root_certificates(roots);
    let tls = if cert.is_empty() && key.is_empty() {
        builder.with_no_client_auth()
    } else {
        let private_key = PrivateKeyDer::from_pem_slice(key.as_bytes())
            .map_err(|_| "Expected an unencrypted PEM clientPrivateKey")?;
        builder
            .with_client_auth_cert(certs(cert)?, private_key)
            .map_err(|_| "Invalid clientCertificate / clientPrivateKey pair")?
    };
    Ok((pg, MakeRustlsConnect::new(tls)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credential_validation() {
        let mut data = json!({"host":"localhost", "user":"postgres", "database":"postgres"});
        let (pg, _) = config(&data).unwrap();
        assert_eq!(pg.get_ports(), &[5432]);
        assert_eq!(pg.get_ssl_mode(), SslMode::Disable);
        data["ssl"] = json!("require");
        data["port"] = json!("5433");
        let (pg, _) = config(&data).unwrap();
        assert_eq!(pg.get_ports(), &[5433]);
        assert_eq!(pg.get_ssl_mode(), SslMode::Require);
        for (field, value) in [
            ("host", json!("")),
            ("host", json!("/tmp")),
            ("database", json!("db\0evil")),
            ("user", json!(null)),
            ("port", json!(-1)),
            ("port", json!(65536)),
            ("port", json!("0")),
            ("ssl", json!("unknown")),
            ("allowUnauthorizedCerts", json!(true)),
            ("sshTunnel", json!(true)),
            ("clientPrivateKey", json!("badkey")),
            ("caCertificate", json!("badcert")),
        ] {
            let mut invalid = data.clone();
            invalid[field] = value;
            assert!(config(&invalid).is_err(), "{field} should fail");
        }
    }
}
