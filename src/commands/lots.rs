//! `wfr lots closed|open` — tax lots, from the CSV exports the web app's
//! "Closed tax lots" page links to.
//!
//! CAPTURED-LIVE (2026-12-30): `GET /api/wealthfront_accounts/<n>/closed-tax-lots-csv`
//! and `…/open-tax-lots-csv` answer `text/csv`. `<n>` is the account's
//! numeric id, not the `ACCB-…` id every other read takes; the numeric id comes
//! from `GET /api/wealthfront_accounts/all-accounts`, which lists both
//! (`accountId`, `externalizedAccountId`).

use pk_cli_core::{output, CliError};
use serde_json::{json, Map, Value};

use super::Ctx;
use crate::csv;

/// Which export to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Closed,
    Open,
}

impl Which {
    fn slug(self) -> &'static str {
        match self {
            Which::Closed => "closed-tax-lots-csv",
            Which::Open => "open-tax-lots-csv",
        }
    }
}

pub const ALL_ACCOUNTS: &str = "/api/wealthfront_accounts/all-accounts";

/// The numeric id for an `ACCB-…` id (or a numeric id passed as is).
pub(crate) fn numeric_id(all: &Value, account: &str) -> Option<String> {
    if !account.is_empty() && account.chars().all(|c| c.is_ascii_digit()) {
        return Some(account.to_string());
    }
    let mut stack = vec![all];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(m) => {
                let ext = m.get("externalizedAccountId").and_then(Value::as_str);
                if ext == Some(account) {
                    if let Some(id) = m.get("accountId") {
                        return match id {
                            Value::Number(n) => Some(n.to_string()),
                            Value::String(s) if !s.is_empty() => Some(s.clone()),
                            _ => None,
                        };
                    }
                }
                stack.extend(m.values());
            }
            Value::Array(a) => stack.extend(a.iter()),
            _ => {}
        }
    }
    None
}

/// `Closed Date` → `closed_date`, `Cost Basis ($)` → `cost_basis`.
pub(crate) fn snake(header: &str) -> String {
    let mut out = String::new();
    for c in header.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

/// Rows of the CSV as objects keyed by snake-cased header. Dates become ISO,
/// amounts plain decimals; any other cell stays as the export wrote it.
pub(crate) fn rows(text: &str) -> Result<(Vec<String>, Vec<Value>), CliError> {
    let mut recs = csv::parse(text).into_iter();
    let header = recs
        .next()
        .ok_or_else(|| CliError::Upstream("the tax-lot export was empty".into()))?;
    let keys: Vec<String> = header.iter().map(|h| snake(h)).collect();
    let mut out = Vec::new();
    for rec in recs {
        if rec.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let mut m = Map::new();
        for (k, cell) in keys.iter().zip(rec.iter()) {
            let cell = cell.trim();
            if cell.is_empty() || k.is_empty() {
                continue;
            }
            let v = if k.contains("date") {
                csv::parse_date(cell)
                    .map(Value::String)
                    .unwrap_or_else(|| Value::String(cell.into()))
            } else if cell.starts_with(['$', '(', '-']) || cell.contains('$') {
                csv::parse_amount(cell)
                    .map(|m| Value::String(m.amount))
                    .unwrap_or_else(|| Value::String(cell.into()))
            } else {
                Value::String(cell.into())
            };
            m.insert(k.clone(), v);
        }
        out.push(Value::Object(m));
    }
    Ok((keys, out))
}

pub fn list(ctx: &Ctx, which: Which, raw: bool) -> Result<(), CliError> {
    let account = ctx.account_id()?.to_string();
    let wf = ctx.client()?;
    let all = wf.get_json(ALL_ACCOUNTS)?;
    let id = numeric_id(&all, &account).ok_or_else(|| {
        CliError::NotFound(format!(
            "account {account} is not in {ALL_ACCOUNTS} — list ids with `wfr accounts list`"
        ))
    })?;
    let text = wf.get_text(&format!("/api/wealthfront_accounts/{id}/{}", which.slug()))?;
    if raw {
        print!("{text}");
        return Ok(());
    }
    let (columns, lots) = rows(&text)?;
    let dto = json!({
        "schema": "tax-lots/v1",
        "account": account,
        "status": match which { Which::Closed => "closed", Which::Open => "open" },
        "columns": columns,
        "lots": lots,
    });
    if ctx.json {
        output::json(&dto);
    } else {
        println!(
            "{} {} lot(s)",
            lots.len(),
            dto["status"].as_str().unwrap_or("")
        );
    }
    Ok(())
}
