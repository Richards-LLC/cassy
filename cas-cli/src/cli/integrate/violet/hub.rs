use anyhow::{Context, Result};
use cmcp_core::config::violet_credential_value;
use serde::Deserialize;
use url::Url;

use crate::cloud::{CloudConfig, DeviceConfig};

use super::{EnvLookup, VioletArgs, resolve_label};

/// Where an operator is told to put the two values. Named in every remedy so
/// the message is actionable without opening the onboarding doc.
pub const HUB_CLIENT_ROUTE: &str = "/api/clients";
pub const HUB_BYPASS_ROUTE: &str = "/api/bypass";
pub const HUB_CLIENT_ISSUE: &str = "violet_ps#5";
pub const VERCEL_PROJECT: &str = "violet_ps";

/// Secrets returned by the hub or a bypass fallback. This type never crosses
/// the report/terminal boundary; it exists only long enough to populate the
/// machine credentials file and the current process environment.
#[derive(Clone)]
pub(super) struct CredentialValues {
    pub(super) token: String,
    pub(super) bypass: String,
}

impl std::fmt::Debug for CredentialValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialValues")
            .field("token", &"<redacted>")
            .field("bypass", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HubClientError {
    RouteUnavailable,
    Unauthorized,
    Forbidden,
    LabelTaken,
    /// `409 not_a_member`: Violet is not in the channel.
    NotAMember,
    /// `409 channel_mapped`: another project owns the channel.
    ChannelMapped,
    /// `404 not_found` from a mapping route.
    NotFound,
    HttpStatus(u16),
    Transport(String),
    InvalidResponse,
}

impl std::fmt::Display for HubClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RouteUnavailable => write!(f, "route unavailable"),
            Self::Unauthorized => write!(f, "unauthorized"),
            Self::Forbidden => write!(f, "forbidden"),
            Self::LabelTaken => write!(f, "label taken"),
            Self::NotAMember => write!(f, "not a member"),
            Self::ChannelMapped => write!(f, "channel mapped to another project"),
            Self::NotFound => write!(f, "not found"),
            Self::HttpStatus(status) => write!(f, "HTTP {status}"),
            Self::Transport(error) => write!(f, "transport error: {error}"),
            Self::InvalidResponse => write!(f, "invalid response"),
        }
    }
}

pub(super) trait HubClient {
    fn create_client(
        &self,
        hub_url: &str,
        cloud_token: &str,
        label: &str,
    ) -> std::result::Result<(String, Option<String>), HubClientError>;
    fn fetch_bypass(
        &self,
        hub_url: &str,
        cloud_token: &str,
    ) -> std::result::Result<String, HubClientError>;
    /// `PUT /api/channels/{channel}` with `{project_id, replace}`.
    fn map_channel(
        &self,
        _hub_url: &str,
        _cloud_token: &str,
        _channel: &str,
        _project_id: &str,
        _replace: bool,
    ) -> std::result::Result<ChannelMapping, HubClientError> {
        Err(HubClientError::RouteUnavailable)
    }
    /// `DELETE /api/channels/{channel_id}`.
    fn unmap_channel(
        &self,
        _hub_url: &str,
        _cloud_token: &str,
        _channel_id: &str,
    ) -> std::result::Result<(), HubClientError> {
        Err(HubClientError::RouteUnavailable)
    }
}

/// The hub's channel→project mapping route (violet_ps push-wake §1.5).
pub const HUB_CHANNEL_ROUTE: &str = "/api/channels";

/// One row of the hub's channel→project mapping.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct ChannelMapping {
    pub(super) channel_id: String,
    pub(super) channel_name: String,
    pub(super) project_id: String,
}

/// The hub's JSON `error` code from a failed response body, if any.
fn hub_error_code(response: ureq::Response) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(&response.into_string().ok()?)
        .ok()?
        .get("error")?
        .as_str()
        .map(str::to_string)
}

fn classify_channel_status(status: u16, code: Option<&str>) -> HubClientError {
    match (status, code) {
        (409, Some("not_a_member")) => HubClientError::NotAMember,
        (409, Some("channel_mapped")) => HubClientError::ChannelMapped,
        (404, Some("not_found")) => HubClientError::NotFound,
        _ => classify_hub_status(status),
    }
}

fn hub_route_url(hub_url: &str, route: &str) -> std::result::Result<String, HubClientError> {
    let mut url = Url::parse(hub_url).map_err(|_| HubClientError::InvalidResponse)?;
    url.set_path(route);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn classify_hub_status(status: u16) -> HubClientError {
    match status {
        401 => HubClientError::Unauthorized,
        403 => HubClientError::Forbidden,
        404 | 405 => HubClientError::RouteUnavailable,
        _ => HubClientError::HttpStatus(status),
    }
}

pub(super) struct ProcessHubClient;

impl HubClient for ProcessHubClient {
    fn map_channel(
        &self,
        hub_url: &str,
        cloud_token: &str,
        channel: &str,
        project_id: &str,
        replace: bool,
    ) -> std::result::Result<ChannelMapping, HubClientError> {
        let url = hub_route_url(hub_url, &format!("{HUB_CHANNEL_ROUTE}/{channel}"))?;
        match ureq::put(&url)
            .set("Authorization", &format!("Bearer {cloud_token}"))
            .set("Content-Type", "application/json")
            .send_json(serde_json::json!({ "project_id": project_id, "replace": replace }))
        {
            Ok(response) => response
                .into_json::<ChannelMapping>()
                .map_err(|_| HubClientError::InvalidResponse),
            Err(ureq::Error::Status(status, response)) => Err(classify_channel_status(
                status,
                hub_error_code(response).as_deref(),
            )),
            Err(ureq::Error::Transport(error)) => Err(HubClientError::Transport(error.to_string())),
        }
    }

    fn unmap_channel(
        &self,
        hub_url: &str,
        cloud_token: &str,
        channel_id: &str,
    ) -> std::result::Result<(), HubClientError> {
        let url = hub_route_url(hub_url, &format!("{HUB_CHANNEL_ROUTE}/{channel_id}"))?;
        match ureq::delete(&url)
            .set("Authorization", &format!("Bearer {cloud_token}"))
            .call()
        {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(status, response)) => Err(classify_channel_status(
                status,
                hub_error_code(response).as_deref(),
            )),
            Err(ureq::Error::Transport(error)) => Err(HubClientError::Transport(error.to_string())),
        }
    }

    fn create_client(
        &self,
        hub_url: &str,
        cloud_token: &str,
        label: &str,
    ) -> std::result::Result<(String, Option<String>), HubClientError> {
        let url = hub_route_url(hub_url, HUB_CLIENT_ROUTE)?;
        let response = ureq::post(&url)
            .set("Authorization", &format!("Bearer {cloud_token}"))
            .set("Content-Type", "application/json")
            .send_json(serde_json::json!({
                "label": label,
                "connector": "slack",
            }));
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                if status == 409 {
                    let body = response.into_string().unwrap_or_default();
                    let is_taken = serde_json::from_str::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("error")
                                .and_then(serde_json::Value::as_str)
                                .map(|error| error == "label_taken")
                        })
                        .unwrap_or(false);
                    return Err(if is_taken {
                        HubClientError::LabelTaken
                    } else {
                        HubClientError::HttpStatus(status)
                    });
                }
                return Err(classify_hub_status(status));
            }
            Err(ureq::Error::Transport(error)) => {
                return Err(HubClientError::Transport(error.to_string()));
            }
        };
        let body = response
            .into_json::<serde_json::Value>()
            .map_err(|_| HubClientError::InvalidResponse)?;
        let token = body
            .get("token")
            .and_then(serde_json::Value::as_str)
            .filter(|token| !token.trim().is_empty())
            .ok_or(HubClientError::InvalidResponse)?
            .to_string();
        let bypass = body
            .get("bypass")
            .and_then(serde_json::Value::as_str)
            .filter(|bypass| !bypass.trim().is_empty())
            .map(str::to_string);
        Ok((token, bypass))
    }

    fn fetch_bypass(
        &self,
        hub_url: &str,
        cloud_token: &str,
    ) -> std::result::Result<String, HubClientError> {
        let url = hub_route_url(hub_url, HUB_BYPASS_ROUTE)?;
        let response = ureq::get(&url)
            .set("Authorization", &format!("Bearer {cloud_token}"))
            .call();
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => return Err(classify_hub_status(status)),
            Err(ureq::Error::Transport(error)) => {
                return Err(HubClientError::Transport(error.to_string()));
            }
        };
        let body = response
            .into_json::<serde_json::Value>()
            .map_err(|_| HubClientError::InvalidResponse)?;
        body.get("bypass")
            .and_then(serde_json::Value::as_str)
            .filter(|bypass| !bypass.trim().is_empty())
            .map(str::to_string)
            .ok_or(HubClientError::InvalidResponse)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BypassReadError {
    HttpStatus(u16),
    Transport(String),
    InvalidResponse,
}

pub(super) trait BypassReader {
    fn read(
        &self,
        vercel_token: &str,
        project: &str,
    ) -> std::result::Result<String, BypassReadError>;
}

pub(super) struct ProcessBypassReader;

impl BypassReader for ProcessBypassReader {
    fn read(
        &self,
        vercel_token: &str,
        project: &str,
    ) -> std::result::Result<String, BypassReadError> {
        let url = format!("https://api.vercel.com/v1/projects/{project}/protection-bypass");
        let response = ureq::get(&url)
            .set("Authorization", &format!("Bearer {vercel_token}"))
            .call();
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => return Err(BypassReadError::HttpStatus(status)),
            Err(ureq::Error::Transport(error)) => {
                return Err(BypassReadError::Transport(error.to_string()));
            }
        };
        let body = response
            .into_json::<serde_json::Value>()
            .map_err(|_| BypassReadError::InvalidResponse)?;
        ["bypass", "secret", "protectionBypass"]
            .iter()
            .find_map(|key| {
                body.get(*key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_string)
            })
            .ok_or(BypassReadError::InvalidResponse)
    }
}

pub(super) trait SecretPrompt {
    fn read(&self) -> Result<String>;
}

pub(super) struct ProcessSecretPrompt;

impl SecretPrompt for ProcessSecretPrompt {
    fn read(&self) -> Result<String> {
        inquire::Password::new("Vercel protection bypass secret")
            .without_confirmation()
            .prompt()
            .context("could not read the Vercel bypass secret")
    }
}

pub(super) trait DeviceIdentity {
    fn hostname(&self) -> Option<String>;
    fn device_id(&self) -> Result<Option<String>>;
}

pub(super) struct ProcessDeviceIdentity;

impl DeviceIdentity for ProcessDeviceIdentity {
    fn hostname(&self) -> Option<String> {
        DeviceConfig::hostname()
    }

    fn device_id(&self) -> Result<Option<String>> {
        DeviceConfig::load()
            .map_err(|error| anyhow::anyhow!(error.to_string()))
            .map(|config| config.map(|config| config.device_id))
    }
}

fn provisioning_error(args: &str) -> anyhow::Error {
    anyhow::anyhow!(args.to_string())
}

fn hub_auth_error(error: &HubClientError) -> anyhow::Error {
    match error {
        HubClientError::Unauthorized | HubClientError::Forbidden => anyhow::anyhow!(
            "hub route POST {HUB_CLIENT_ROUTE} rejected the Cassy Cloud login ({}); run `cas login` and retry",
            error
        ),
        HubClientError::RouteUnavailable => {
            anyhow::anyhow!("hub route POST {HUB_CLIENT_ROUTE} not available ({HUB_CLIENT_ISSUE})")
        }
        _ => anyhow::anyhow!("hub route POST {HUB_CLIENT_ROUTE} failed: {error}"),
    }
}

// gate-audit[bypass]: selector Selects a legacy credential name from configuration; not an admission bypass.
fn fallback_bypass(
    env: &dyn EnvLookup,
    vercel: &dyn BypassReader,
    prompt: &dyn SecretPrompt,
) -> Result<String> {
    if let Some(token) = env
        .get("VERCEL_TOKEN")
        .filter(|token| !token.trim().is_empty())
    {
        if let Ok(bypass) = vercel.read(&token, VERCEL_PROJECT)
            && !bypass.trim().is_empty()
        {
            return Ok(bypass);
        }
    }
    let bypass = prompt.read()?;
    anyhow::ensure!(
        !bypass.trim().is_empty(),
        "the Vercel bypass secret cannot be empty"
    );
    Ok(bypass)
}

fn mint_client(
    args: &VioletArgs,
    label: &str,
    cloud_token: &str,
    hub: &dyn HubClient,
    device: &dyn DeviceIdentity,
) -> Result<(String, Option<String>, String)> {
    match hub.create_client(&args.url, cloud_token, label) {
        Ok((token, bypass)) => Ok((token, bypass, label.to_string())),
        Err(HubClientError::LabelTaken) => {
            let device_id = device
                .device_id()?
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| {
                    provisioning_error(&format!(
                        "hub route POST {HUB_CLIENT_ROUTE} reported label_taken; no device id is available in ~/.config/cas/device.json"
                    ))
                })?;
            let suffix: String = device_id.chars().take(6).collect();
            let retry_label = format!("{label}_{suffix}");
            let (token, bypass) = hub
                .create_client(&args.url, cloud_token, &retry_label)
                .map_err(|error| match error {
                    HubClientError::LabelTaken => provisioning_error(&format!(
                        "hub route POST {HUB_CLIENT_ROUTE} rejected both labels as taken"
                    )),
                    other => hub_auth_error(&other),
                })?;
            Ok((token, bypass, retry_label))
        }
        Err(error) => Err(hub_auth_error(&error)),
    }
}

pub(super) fn provision_credentials(
    args: &VioletArgs,
    env: &dyn EnvLookup,
    hub: &dyn HubClient,
    vercel: &dyn BypassReader,
    prompt: &dyn SecretPrompt,
    device: &dyn DeviceIdentity,
) -> Result<(String, CredentialValues)> {
    let cloud_token = CloudConfig::load_effective()
        .token
        .filter(|token| !token.trim().is_empty());
    provision_credentials_with_cloud_token(
        args,
        env,
        cloud_token.as_deref(),
        hub,
        vercel,
        prompt,
        device,
    )
}

// gate-audit[existing_bypass]: selector Describes an existing credential value; no policy decision.
// gate-audit[hub_bypass]: selector Describes an existing hub credential value; no policy decision.
pub(super) fn provision_credentials_with_cloud_token(
    args: &VioletArgs,
    env: &dyn EnvLookup,
    cloud_token: Option<&str>,
    hub: &dyn HubClient,
    vercel: &dyn BypassReader,
    prompt: &dyn SecretPrompt,
    device: &dyn DeviceIdentity,
) -> Result<(String, CredentialValues)> {
    let label = resolve_label(args.label.as_deref(), device.hostname().as_deref());
    let token_env = args.resolved_token_env_for_label(&label);
    let existing_token = violet_credential_value(&token_env, |name| env.get(name))
        .filter(|value| !value.trim().is_empty());
    let existing_bypass = violet_credential_value(args.bypass_env.trim(), |name| env.get(name))
        .filter(|value| !value.trim().is_empty());
    if existing_token.is_some() && existing_bypass.is_some() {
        return Ok((
            label,
            CredentialValues {
                token: existing_token.unwrap_or_default(),
                bypass: existing_bypass.unwrap_or_default(),
            },
        ));
    }

    let (token, hub_bypass, cloud_token, actual_label) = if let Some(token) = existing_token {
        (token, None, cloud_token.map(str::to_string), label.clone())
    } else {
        let cloud_token = cloud_token.ok_or_else(|| {
            provisioning_error(&format!(
                "Violet onboarding requires an existing Cassy Cloud login for hub route POST {HUB_CLIENT_ROUTE}; run `cas login` and retry"
            ))
        })?;
        let (token, bypass, actual_label) = mint_client(args, &label, cloud_token, hub, device)?;
        (token, bypass, Some(cloud_token.to_string()), actual_label)
    };
    let bypass = if let Some(bypass) = existing_bypass {
        bypass
    } else if let Some(bypass) = hub_bypass {
        bypass
    } else {
        match cloud_token {
            Some(cloud_token) => match hub.fetch_bypass(&args.url, &cloud_token) {
                Ok(bypass) => bypass,
                Err(HubClientError::RouteUnavailable) => fallback_bypass(env, vercel, prompt)?,
                Err(error @ (HubClientError::Unauthorized | HubClientError::Forbidden)) => {
                    return Err(anyhow::anyhow!(
                        "hub route GET {HUB_BYPASS_ROUTE} rejected the Cassy Cloud login ({}); run `cas login` and retry",
                        error
                    ));
                }
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "hub route GET {HUB_BYPASS_ROUTE} failed: {error}"
                    ));
                }
            },
            None => fallback_bypass(env, vercel, prompt)?,
        }
    };
    Ok((actual_label, CredentialValues { token, bypass }))
}

// ---------------------------------------------------------------------------
// Channel → project mapping (cas-a897)
// ---------------------------------------------------------------------------

/// What `--channel`, `--channel-replace` and `--channel-remove` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChannelRequest {
    pub(super) channel: Option<String>,
    pub(super) replace: bool,
    pub(super) remove: Option<String>,
}

impl ChannelRequest {
    pub(super) fn from_args(args: &VioletArgs) -> Self {
        Self {
            channel: args.channel.clone(),
            replace: args.channel_replace,
            remove: args.channel_remove.clone(),
        }
    }
}

/// A Slack channel name or id as one URL path segment: `#` stripped, and only
/// the characters Slack names and ids use.
fn channel_segment(raw: &str) -> Result<String> {
    let channel = raw.trim().trim_start_matches('#');
    anyhow::ensure!(
        !channel.is_empty()
            && channel
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "{raw:?} is not a Slack channel name or id"
    );
    Ok(channel.to_string())
}

/// Map (or unmap) a Slack channel for this project through the hub, with the
/// Cassy Cloud login that also authorizes `POST {HUB_CLIENT_ROUTE}`. Returns
/// the receipt line, or `None` when nothing was asked.
pub(super) fn register_channel_mapping(
    request: &ChannelRequest,
    hub_url: &str,
    cloud_token: Option<&str>,
    project_id: Option<&str>,
    hub: &dyn HubClient,
) -> Result<Option<String>> {
    if request.channel.is_none() && request.remove.is_none() {
        return Ok(None);
    }
    let cloud_token = cloud_token.ok_or_else(|| {
        anyhow::anyhow!(
            "mapping a Slack channel needs a Cassy Cloud login (hub route {HUB_CHANNEL_ROUTE}); \
             run `cas login` and retry"
        )
    })?;
    if let Some(raw) = &request.remove {
        let channel_id = channel_segment(raw)?;
        anyhow::ensure!(
            channel_id.starts_with(['C', 'G'])
                && channel_id
                    .chars()
                    .skip(1)
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
            "--channel-remove takes the channel id (C… or G…), not a name: {raw}"
        );
        return match hub.unmap_channel(hub_url, cloud_token, &channel_id) {
            Ok(()) => Ok(Some(format!("channel mapping: unmapped {channel_id}"))),
            Err(HubClientError::NotFound) => Ok(Some(format!(
                "channel mapping: {channel_id} was not mapped"
            ))),
            Err(error) => Err(channel_mapping_error(&error, &channel_id)),
        };
    }
    let raw = request.channel.as_deref().unwrap_or_default();
    let channel = channel_segment(raw)?;
    let project_id = project_id.ok_or_else(|| {
        anyhow::anyhow!(
            "cannot map #{channel}: this project has no canonical Cloud id; set one with \
             `cas cloud project set` and retry"
        )
    })?;
    let mapping = hub
        .map_channel(hub_url, cloud_token, &channel, project_id, request.replace)
        .map_err(|error| channel_mapping_error(&error, &channel))?;
    Ok(Some(format!(
        "channel mapping: #{} ({}) → {}",
        mapping.channel_name, mapping.channel_id, mapping.project_id
    )))
}

fn channel_mapping_error(error: &HubClientError, channel: &str) -> anyhow::Error {
    match error {
        HubClientError::NotAMember => anyhow::anyhow!(
            "the hub refused to map #{channel}: invite @Violet to #{channel} first, then re-run"
        ),
        HubClientError::ChannelMapped => anyhow::anyhow!(
            "#{channel} is already mapped to another project; re-run with --channel-replace if \
             this project should own it"
        ),
        HubClientError::Unauthorized | HubClientError::Forbidden => anyhow::anyhow!(
            "the hub rejected the Cassy Cloud login for {HUB_CHANNEL_ROUTE} ({error}); run \
             `cas login` and retry"
        ),
        HubClientError::RouteUnavailable => anyhow::anyhow!(
            "this hub has no channel mapping route ({HUB_CHANNEL_ROUTE}); update the hub first"
        ),
        other => anyhow::anyhow!("hub route {HUB_CHANNEL_ROUTE} failed for #{channel}: {other}"),
    }
}
