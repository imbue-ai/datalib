//! Read-only account probe: one request, who the credential signs in
//! as. Granola has nothing to pick from, so no list is offered. Nothing
//! is stored.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use datalib_etl_granola_config::GranolaConfig;
use datalib_probe::{ProbeAccount, ProbeAsk, ProbeReport};

use crate::ingest::mcp;

pub async fn probe(config: &GranolaConfig, ask: ProbeAsk) -> Result<ProbeReport> {
    config.validate()?;
    if config.mcp.is_none() {
        return Err(anyhow!(
            "this granola source has no `mcp` table, so there is no connection to test. \
             Granola's MCP server is the one way in; set `mcp` to select it."
        ));
    }
    if let ProbeAsk::List(list) = ask {
        bail!("a Granola source has no `{}` list", list.as_str());
    }
    let text = mcp::call(
        mcp::tool_request("get_account_info", json!({})),
        &config.latchkey_settings,
    )
    .await
    .map_err(|e| anyhow!("{e}"))?;
    let account: Value =
        serde_json::from_str(&text).context("get_account_info answered something not JSON")?;
    Ok(report(&account))
}

/// The account as `get_account_info` names it: its address, and the
/// workspace whose meetings it reads.
pub fn report(account: &Value) -> ProbeReport {
    let email = account
        .get("email")
        .and_then(Value::as_str)
        .map(String::from);
    let workspace = account
        .pointer("/active_workspace/display_name")
        .and_then(Value::as_str);
    ProbeReport {
        mode: "mcp".to_string(),
        account: ProbeAccount {
            id: email.clone().unwrap_or_default(),
            address: email,
            display_name: workspace.map(|w| format!("Granola workspace {w}")),
            message_estimate: None,
        },
        items: Vec::new(),
        notes: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_is_named_by_its_email_and_workspace() {
        let r = report(
            &json!({"email": "picard@enterprise.starfleet", "mcp_plan": "paid",
            "active_workspace": {"id": "w1", "display_name": "Enterprise"},
            "sign_out_url": "never shown"}),
        );
        assert_eq!(r.account.id, "picard@enterprise.starfleet");
        assert_eq!(
            r.account.address.as_deref(),
            Some("picard@enterprise.starfleet")
        );
        assert_eq!(
            r.account.display_name.as_deref(),
            Some("Granola workspace Enterprise")
        );
        assert!(r.items.is_empty());
    }
}
