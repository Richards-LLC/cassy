//! Project policy for native tools and proxied MCP calls.
use cas_factory::spec_resolver::LocalConfig;
use serde_json::{Map, Value};
use std::path::Path;

pub fn web_allowed(root: &Path) -> bool {
    LocalConfig::load(root).is_ok_and(|local| local.is_none_or(|policy| policy.external_web_ok))
}

fn compact(name: &str) -> String {
    name.replace(['_', '-'], "").to_ascii_lowercase()
}

fn image_tool(name: &str) -> bool {
    [
        "imagegen",
        "generateimage",
        "createimage",
        "editimage",
        "imageedit",
        "texttoimage",
        "imagetoimage",
        "txt2img",
        "img2img",
        "genimage",
        "renderimage",
        "imagecreate",
    ]
    .iter()
    .any(|alias| name.contains(alias))
}

fn web_tool(name: &str) -> bool {
    matches!(name, "websearch" | "webfetch" | "searchweb" | "exasearch")
}

pub fn check_native(root: &Path, name: &str, input: Option<&Value>) -> Result<(), String> {
    let (server, tool) = name
        .strip_prefix("mcp__")
        .and_then(|s| s.split_once("__"))
        .unwrap_or(("", name));
    if server.is_empty() && !image_tool(&compact(tool)) && !web_tool(&compact(tool)) {
        return Ok(());
    }
    if let Some(local) = LocalConfig::load(root).map_err(|e| e.to_string())? {
        check(&local, server, server, tool, input.and_then(Value::as_object), None)?;
    }
    Ok(())
}

pub fn check(
    local: &LocalConfig,
    server: &str,
    public_server: &str,
    tool: &str,
    args: Option<&Map<String, Value>>,
    endpoint: Option<&str>,
) -> Result<(), String> {
    let name = compact(tool);
    if !local.external_web_ok && web_tool(&name) {
        return Err(format!(
            "llm.local.external_web_ok=false refused {public_server}.{tool}"
        ));
    }
    let listed = !server.is_empty() && local.image_mcp_servers.iter().any(|s| s == server);
    let source = compact(server);
    let image_route = image_tool(&name)
        || image_tool(&source)
        || (matches!(name.as_str(), "generate" | "edit" | "create")
            && (source.contains("image") || source.contains("comfyui")));
    if !listed && !image_route {
        return Ok(());
    }
    if !listed {
        return Err(format!(
            "llm.local_only=true refused image tool {public_server}.{tool}. Use a server in llm.local.image_mcp_servers."
        ));
    }
    // Stdio servers are trusted by name. An HTTP upstream or an explicit
    // destination in a call must also match a configured host exactly.
    let check_host = |address: &str| {
        let address = if address.contains("://") {
            address.to_string()
        } else {
            format!("http://{address}")
        };
        let url = url::Url::parse(&address)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"));
        let host = url.as_ref().and_then(url::Url::host_str);
        if host.is_some_and(|h| {
            local
                .image_hosts
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(h))
        }) {
            Ok(())
        } else {
            Err(format!(
                "llm.local_only=true refused {public_server}.{tool} host {:?}. Use a host in llm.local.image_hosts.",
                host.unwrap_or("<invalid>")
            ))
        }
    };
    if let Some(endpoint) = endpoint {
        check_host(endpoint)?;
    }
    for (key, value) in args.into_iter().flatten() {
        if matches!(
            compact(key).as_str(),
            "host"
                | "hostname"
                | "url"
                | "endpoint"
                | "baseurl"
                | "apiurl"
                | "serverurl"
                | "server"
                | "apibase"
                | "imagehost"
                | "apihost"
                | "apiendpoint"
        ) {
            check_host(value.as_str().unwrap_or_default())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_image_routes_require_allowed_server_and_host() {
        let local = LocalConfig {
            image_hosts: vec!["render.test".into()],
            image_mcp_servers: vec!["studio".into()],
            ..Default::default()
        };
        let call = |server, endpoint, args: Value| {
            check(&local, server, server, "generate_image", args.as_object(), endpoint)
        };
        call("studio", Some("http://render.test:8080/mcp"), Value::Null).unwrap();
        assert!(
            call("outside", None, Value::Null)
                .unwrap_err()
                .contains("image_mcp_servers")
        );
        assert!(
            call("studio", Some("https://render.test.invalid"), Value::Null)
                .unwrap_err()
                .contains("image_hosts")
        );
        let denied = call(
            "studio",
            None,
            serde_json::json!({"baseURL":"https://private@wrong.test"}),
        )
        .unwrap_err();
        assert!(denied.contains("wrong.test") && !denied.contains("private"));
        assert!(check(&local, "", "", "WebFetch", None, None).is_err());
    }
}
