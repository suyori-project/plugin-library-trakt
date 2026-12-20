use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use suyori_contracts::{
    buffa::MessageField,
    buffa_types::google::protobuf::Timestamp,
    connectrpc::ConnectError,
    suyori::plugin::v1::{StartTrackerOAuthResponse, TrackerAuthContext},
};
use time::OffsetDateTime;
use url::Url;

use super::api::{Api, Result, decode, malformed};
use crate::config::valid_callback;

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    created_at: Option<i64>,
    token_type: String,
}

impl Api<'_> {
    fn callback(&self, uri: &str) -> Result<()> {
        let pin = &self.config.oauth_redirect_uri;
        if !valid_callback(uri) || (!pin.is_empty() && pin != uri) {
            return Err(ConnectError::invalid_argument(
                "A registered Trakt HTTPS callback is required",
            ));
        }
        Ok(())
    }

    pub(crate) fn start(&self, redirect: &str, state: &str) -> Result<StartTrackerOAuthResponse> {
        self.callback(redirect)?;
        if state.trim().is_empty() {
            return Err(ConnectError::invalid_argument("OAuth state is required"));
        }
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| ConnectError::internal("Cannot create PKCE verifier"))?;
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref());
        let mut url = Url::parse(&self.config.oauth_authorize_url).map_err(|_| {
            ConnectError::failed_precondition("Invalid Trakt authorization endpoint")
        })?;
        url.query_pairs_mut()
            .append_pair("client_id", self.client_id()?)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect)
            .append_pair("state", state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(StartTrackerOAuthResponse {
            authorization_url: url.into(),
            flow_context: verifier.into_bytes(),
            ..Default::default()
        })
    }

    pub(crate) async fn exchange(
        &self,
        code: &str,
        redirect: &str,
        context: &[u8],
    ) -> Result<TrackerAuthContext> {
        self.callback(redirect)?;
        if code.trim().is_empty()
            || context.len() != 43
            || !context
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(ConnectError::invalid_argument(
                "Authorization code and PKCE flow context are required",
            ));
        }
        let verifier = std::str::from_utf8(context)
            .map_err(|_| ConnectError::invalid_argument("Invalid flow context"))?;
        let mut auth = self
            .grant(json!({
                "client_id":self.client_id()?,"grant_type":"authorization_code","code":code,
                "redirect_uri":redirect,"code_verifier":verifier
            }))
            .await?;
        let profile: Value = self
            .account(&auth.access_token)?
            .json("/users/settings")
            .await?;
        auth.account_handle = profile["user"]["username"]
            .as_str()
            .or_else(|| profile["user"]["ids"]["slug"].as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(malformed)?
            .to_owned();
        Ok(auth)
    }

    pub(crate) async fn refresh(
        &self,
        refresh: &str,
        redirect: &str,
    ) -> Result<TrackerAuthContext> {
        self.callback(redirect)?;
        if refresh.trim().is_empty() {
            return Err(ConnectError::invalid_argument("Refresh token is required"));
        }
        // A refresh consumes its input. Return the rotated pair immediately
        // so a subsequent profile lookup cannot lose the new credentials.
        self.grant(json!({
            "client_id":self.client_id()?,"grant_type":"refresh_token",
            "refresh_token":refresh,"redirect_uri":redirect
        }))
        .await
    }

    async fn grant(&self, body: Value) -> Result<TrackerAuthContext> {
        let request = self
            .client
            .post(self.config.effective_oauth_token_url())
            .json(&body);
        let grant: Grant = decode(self.send(request, true).await?).await?;
        if !grant.token_type.eq_ignore_ascii_case("bearer")
            || grant.access_token.trim().is_empty()
            || grant.refresh_token.trim().is_empty()
            || grant.expires_in <= 0
        {
            return Err(malformed());
        }
        let seconds = grant
            .created_at
            .unwrap_or_else(|| OffsetDateTime::now_utc().unix_timestamp())
            .checked_add(grant.expires_in)
            .filter(|s| (1..=253402300799).contains(s))
            .ok_or_else(malformed)?;
        Ok(TrackerAuthContext {
            access_token: grant.access_token,
            refresh_token: grant.refresh_token,
            expires_at: MessageField::some(Timestamp {
                seconds,
                ..Default::default()
            }),
            ..Default::default()
        })
    }
}
