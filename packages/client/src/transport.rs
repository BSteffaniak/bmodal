//! The gRPC channel and the headers Modal expects on every request.

use std::time::Duration;

use bmodal_config::Profile;
use bmodal_proto::api;
use bmodal_proto::api::modal_client_client::ModalClientClient;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, ClientTlsConfig};

use crate::ClientError;

/// The generated client, with [`Headers`] on each request.
pub type Stub = ModalClientClient<InterceptedService<Channel, Headers>>;

/// A page of 20,000 log entries is far over tonic's 4 MiB default.
const MAX_MESSAGE: usize = 128 * 1024 * 1024;

/// Adds the token and client version to each request.
#[derive(Clone)]
pub struct Headers(Vec<(&'static str, MetadataValue<Ascii>)>);

impl Interceptor for Headers {
    fn call(
        &mut self,
        mut request: tonic::Request<()>,
    ) -> Result<tonic::Request<()>, tonic::Status> {
        // Added one by one: the request already has headers gRPC itself needs.
        for (name, value) in &self.0 {
            request.metadata_mut().insert(*name, value.clone());
        }
        Ok(request)
    }
}

pub fn connect(profile: &Profile) -> Result<Stub, ClientError> {
    let setup = |what: &str| ClientError::Setup(what.to_owned());
    let mut endpoint = Channel::from_shared(profile.server_url.clone())
        .map_err(|_| setup("the Modal server_url is not a URL"))?
        .connect_timeout(Duration::from_secs(10))
        .http2_keep_alive_interval(Duration::from_secs(30))
        .keep_alive_while_idle(true);
    if profile.server_url.starts_with("https://") {
        endpoint = endpoint
            .tls_config(ClientTlsConfig::new().with_native_roots())
            .map_err(|e| ClientError::Setup(format!("cannot set up TLS: {e}")))?;
    } else if !is_loopback(&profile.server_url) {
        return Err(setup(
            "refusing to send the Modal token to a server_url without https",
        ));
    }

    let header = |value: &str| -> Result<MetadataValue<Ascii>, ClientError> {
        value
            .parse()
            .map_err(|_| setup("the Modal token has characters a token cannot have"))
    };
    let mut secret = header(&profile.credentials.token_secret)?;
    secret.set_sensitive(true);
    let headers = vec![
        (
            "x-modal-client-version",
            MetadataValue::from_static(bmodal_proto::CLIENT_VERSION),
        ),
        (
            "x-modal-client-type",
            header(&(api::ClientType::Client as i32).to_string())?,
        ),
        ("x-modal-token-id", header(&profile.credentials.token_id)?),
        ("x-modal-token-secret", secret),
    ];

    Ok(
        ModalClientClient::with_interceptor(endpoint.connect_lazy(), Headers(headers))
            .max_decoding_message_size(MAX_MESSAGE),
    )
}

fn is_loopback(url: &str) -> bool {
    let host = url.trim_start_matches("http://");
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|name| {
        host.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
    })
}

#[cfg(test)]
mod tests {
    use bmodal_config::Credentials;

    use super::*;

    fn profile(server_url: &str) -> Profile {
        Profile {
            name: "test".to_owned(),
            credentials: Credentials {
                token_id: "ak-test".to_owned(),
                token_secret: "as-test".to_owned(),
            },
            server_url: server_url.to_owned(),
            environment: None,
        }
    }

    #[test]
    fn headers_are_added_to_the_ones_already_there() {
        let mut request = tonic::Request::new(());
        request
            .metadata_mut()
            .insert("te", MetadataValue::from_static("trailers"));
        let mut headers = Headers(vec![(
            "x-modal-token-id",
            MetadataValue::from_static("ak-1"),
        )]);
        let sent = headers.call(request).unwrap();
        assert!(sent.metadata().contains_key("te"));
        assert!(sent.metadata().contains_key("x-modal-token-id"));
    }

    #[tokio::test]
    async fn the_token_only_travels_over_tls() {
        assert!(connect(&profile("https://api.example.com")).is_ok());
        assert!(connect(&profile("http://localhost:9000")).is_ok());
        for url in ["http://api.example.com", "http://localhost.example.com"] {
            assert!(
                matches!(connect(&profile(url)), Err(ClientError::Setup(_))),
                "{url}"
            );
        }
    }
}
