//! `wfr lots closed|open` — tax lots, from the CSV exports the web app's
//! "Closed tax lots" page links to.
//!
//! VERIFIED-LIVE (2026-12-30): `GET /api/wealthfront_accounts/<n>/closed-tax-lots-csv`
//! and `…/open-tax-lots-csv` answer `text/csv`. `<n>` is the account's
//! numeric id, not the `ACCB-…` id every other read takes; the numeric id comes
//! from `GET /api/wealthfront_accounts/all-accounts`, which lists both
//! (`accountId`, `externalizedAccountId`). `docs/api.md` §4.1 has the shapes.
//!
//! The closed export is a header and one row per closed lot. The open export
//! puts one line above its header (the account's masked label and an "as of"
//! date); the reader finds the header by its column names, takes the date
//! from that line and keeps nothing else of it.

use pk_cli_core::{output, CliError};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::Ctx;
use crate::csv;

pub const SCHEMA: &str = "tax-lots/v1";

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

    pub fn word(self) -> &'static str {
        match self {
            Which::Closed => "closed",
            Which::Open => "open",
        }
    }

    /// The columns a row cannot be read without, as [`csv::norm_header`]
    /// spells them.
    fn required(self) -> &'static [&'static str] {
        match self {
            Which::Closed => &[SYMBOL, ACQUIRED, CLOSED, QUANTITY, COST_BASIS, PROCEEDS],
            Which::Open => &[SYMBOL, ACQUIRED, QUANTITY, COST_BASIS],
        }
    }

    /// The columns the human table shows, by DTO field.
    fn columns(self) -> &'static [&'static str] {
        match self {
            Which::Closed => &[
                "closed",
                "symbol",
                "acquired",
                "quantity",
                "cost_basis",
                "proceeds",
                "realized_gain",
            ],
            Which::Open => &[
                "symbol",
                "acquired",
                "quantity",
                "cost_basis",
                "market_value",
                "unrealized_gain",
            ],
        }
    }
}

pub const ALL_ACCOUNTS: &str = "/api/wealthfront_accounts/all-accounts";

// The headers, normalized (`csv::norm_header`): case and spacing do not count.
const SYMBOL: &str = "symbol";
const NAME: &str = "display name";
const ACQUIRED: &str = "date acquired";
const CLOSED: &str = "closed date";
const QUANTITY: &str = "quantity";
const COST_BASIS: &str = "cost basis";
const PROCEEDS: &str = "total proceeds";
const REALIZED: &str = "realized gain/loss";
const MARKET_VALUE: &str = "market value";
const UNREALIZED: &str = "unrealized gain/loss";

// One lot. Dates are ISO, amounts and quantities plain decimal strings (a
// quantity keeps every decimal place the export gives). `closed`,
// `proceeds` and `realized_gain` are a closed lot's; `market_value` and
// `unrealized_gain` an open lot's, on the export's `as_of` day. A field the
// export did not carry for the row is absent. (Plain comments: doc comments
// would enter the MCP tool's output schema and its size budget.)
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Lot {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub acquired: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    pub quantity: String,
    pub cost_basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proceeds: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_gain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrealized_gain: Option<String>,
}

/// One export, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lots {
    /// The day the open export's values are for, from its first line.
    pub as_of: Option<String>,
    pub lots: Vec<Lot>,
    /// Data rows that could not be read (a required cell missing, or not a
    /// date, an amount or a quantity): in no lot, counted.
    pub unreadable: usize,
}

/// The `tax-lots/v1` document.
#[derive(Debug, Serialize)]
pub struct Dto<'a> {
    pub schema: &'static str,
    pub account: &'a str,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<&'a str>,
    pub lots: &'a [Lot],
}

/// The numeric id for an `ACCB-…` id (or a numeric id passed as is).
pub(crate) fn numeric_id(all: &Value, account: &str) -> Option<String> {
    if is_numeric(account) {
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

fn is_numeric(account: &str) -> bool {
    !account.is_empty() && account.chars().all(|c| c.is_ascii_digit())
}

/// The date of a record holding `as of <date>`, the open export's first line.
fn as_of(record: &[String]) -> Option<String> {
    let line = record.join(",");
    let at = line.to_ascii_lowercase().find("as of")?;
    let rest = line.get(at + "as of".len()..)?.trim();
    csv::parse_date(rest.split_whitespace().next()?)
}

/// A share count: digits with at most one decimal point, no sign.
fn quantity(raw: &str) -> Option<String> {
    let s = raw.trim().replace(',', "");
    let (whole, frac) = s.split_once('.').unwrap_or((&s, ""));
    let digits = |p: &str| p.chars().all(|c| c.is_ascii_digit());
    let any = !whole.is_empty() || !frac.is_empty();
    (any && digits(whole) && digits(frac)).then(|| s.clone())
}

fn amount(raw: &str) -> Option<String> {
    csv::parse_amount(raw).map(|m| m.amount)
}

/// Read one export. The header is the first record that names every
/// required column; a record above it is a preamble, read only for its
/// "as of" date. No such header is a changed export, never zero lots.
pub fn parse(which: Which, text: &str) -> Result<Lots, CliError> {
    let records = csv::parse(text);
    let required = which.required();
    let normalized =
        |r: &[String]| -> Vec<String> { r.iter().map(|h| csv::norm_header(h)).collect() };
    let header_at = records.iter().position(|r| {
        let names = normalized(r);
        required.iter().all(|want| names.iter().any(|n| n == want))
    });
    let Some(header_at) = header_at else {
        return Err(CliError::Upstream(format!(
            "the {0} tax-lot export has no header naming {1}: its format changed; compare \
             `wfr lots {0} --csv` with docs/api.md §4.1",
            which.word(),
            required.join(", "),
        )));
    };
    let as_of = records[..header_at].iter().find_map(|r| as_of(r));
    let names = normalized(&records[header_at]);
    let col = |name: &str| names.iter().position(|n| n == name);
    let cell = |rec: &[String], name: &str| -> Option<String> {
        let v = rec.get(col(name)?)?.trim();
        (!v.is_empty()).then(|| v.to_string())
    };
    let read = |rec: &[String]| -> Option<Lot> {
        let mut lot = Lot {
            symbol: cell(rec, SYMBOL)?,
            name: cell(rec, NAME),
            acquired: csv::parse_date(&cell(rec, ACQUIRED)?)?,
            quantity: quantity(&cell(rec, QUANTITY)?)?,
            cost_basis: amount(&cell(rec, COST_BASIS)?)?,
            ..Lot::default()
        };
        match which {
            Which::Closed => {
                lot.closed = Some(csv::parse_date(&cell(rec, CLOSED)?)?);
                lot.proceeds = Some(amount(&cell(rec, PROCEEDS)?)?);
                lot.realized_gain = cell(rec, REALIZED).and_then(|v| amount(&v));
            }
            Which::Open => {
                lot.market_value = cell(rec, MARKET_VALUE).and_then(|v| amount(&v));
                lot.unrealized_gain = cell(rec, UNREALIZED).and_then(|v| amount(&v));
            }
        }
        Some(lot)
    };

    let mut lots = Vec::new();
    let mut unreadable = 0;
    for rec in records[header_at + 1..]
        .iter()
        .filter(|r| !csv::is_blank(r))
    {
        match read(rec) {
            Some(lot) => lots.push(lot),
            None => unreadable += 1,
        }
    }
    Ok(Lots {
        as_of,
        lots,
        unreadable,
    })
}

/// The export's text for `account` (an `ACCB-…` id or the numeric one).
pub fn fetch(ctx: &Ctx, account: &str, which: Which) -> Result<String, CliError> {
    let wf = ctx.client()?;
    let id = if is_numeric(account) {
        account.to_string()
    } else {
        let all = wf.get_json(ALL_ACCOUNTS)?;
        numeric_id(&all, account).ok_or_else(|| {
            CliError::NotFound(format!(
                "account {account} is not in {ALL_ACCOUNTS}; list ids with `wfr accounts list`"
            ))
        })?
    };
    wf.get_text(&format!("/api/wealthfront_accounts/{id}/{}", which.slug()))
}

pub fn list(ctx: &Ctx, which: Which, raw: bool) -> Result<(), CliError> {
    let account = ctx.account_id()?.to_string();
    let text = fetch(ctx, &account, which)?;
    if raw {
        print!("{text}");
        return Ok(());
    }
    let read = parse(which, &text)?;
    if read.unreadable > 0 && !ctx.quiet {
        eprintln!(
            "note: {1} {0} lot row(s) could not be read and are in no lot; compare \
             `wfr lots {0} --csv` with docs/api.md §4.1",
            which.word(),
            read.unreadable,
        );
    }
    let dto = Dto {
        schema: SCHEMA,
        account: &account,
        status: which.word(),
        as_of: read.as_of.as_deref(),
        lots: &read.lots,
    };
    let value = serde_json::to_value(&dto).unwrap_or_default();
    if ctx.json {
        output::json(&value);
        return Ok(());
    }
    let items = value["lots"].as_array().cloned().unwrap_or_default();
    output::table(&output::table_view(&items, which.columns()));
    if let Some(day) = &read.as_of {
        println!("as of {day}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLOSED_CSV: &str = include_str!("../../tests/fixtures/closed-tax-lots.csv");
    const OPEN_CSV: &str = include_str!("../../tests/fixtures/open-tax-lots.csv");

    #[test]
    fn reads_every_closed_lot_with_its_dates_and_amounts() {
        let read = parse(Which::Closed, CLOSED_CSV).unwrap();
        assert_eq!(read.as_of, None);
        assert_eq!(read.unreadable, 1, "the row with no proceeds");
        assert_eq!(read.lots.len(), 3);
        assert_eq!(
            read.lots[0],
            Lot {
                symbol: "AAAA".into(),
                acquired: "2026-03-02".into(),
                closed: Some("2026-04-10".into()),
                quantity: "1.25000000".into(),
                cost_basis: "100.00".into(),
                proceeds: Some("90.00".into()),
                realized_gain: Some("-10.00".into()),
                ..Lot::default()
            }
        );
        // A gain, and a row with no gain cell: the lot stands, its gain absent.
        assert_eq!(read.lots[1].realized_gain.as_deref(), Some("5.50"));
        assert_eq!(read.lots[2].realized_gain, None);
        assert_eq!(read.lots[2].quantity, "3");
    }

    #[test]
    fn the_open_exports_first_line_gives_its_date_and_nothing_else() {
        let read = parse(Which::Open, OPEN_CSV).unwrap();
        assert_eq!(read.as_of.as_deref(), Some("2026-06-30"));
        assert_eq!(read.unreadable, 0);
        assert_eq!(read.lots.len(), 2);
        let first = &read.lots[0];
        assert_eq!(first.symbol, "AAAA");
        assert_eq!(first.name.as_deref(), Some("Example Fund, Class A"));
        assert_eq!(first.acquired, "2026-05-01");
        assert_eq!(first.cost_basis, "200.00");
        assert_eq!(first.market_value.as_deref(), Some("210.00"));
        assert_eq!(first.unrealized_gain.as_deref(), Some("10.00"));
        assert_eq!(first.closed, None);
        assert_eq!(first.proceeds, None);
        let dto = serde_json::to_value(Dto {
            schema: SCHEMA,
            account: "ACCT-XXXX-0001",
            status: "open",
            as_of: read.as_of.as_deref(),
            lots: &read.lots,
        })
        .unwrap();
        assert!(
            !dto.to_string().contains("XXXX0000"),
            "the first line's account label never reaches the document"
        );
        assert!(dto["lots"][0].get("closed").is_none(), "omitted, not null");
    }

    #[test]
    fn an_export_with_no_header_is_an_error_never_zero_lots() {
        for text in ["", "Date,Amount\n2026-01-01,1.00\n"] {
            let err = parse(Which::Closed, text).unwrap_err();
            assert!(err.to_string().contains("no header"), "{err}");
        }
        // The open export's header does not serve the closed reader.
        assert!(parse(Which::Closed, OPEN_CSV).is_err());
    }

    #[test]
    fn a_header_alone_is_zero_lots() {
        let header = CLOSED_CSV.lines().next().unwrap();
        let read = parse(Which::Closed, &format!("{header}\n")).unwrap();
        assert!(read.lots.is_empty());
        assert_eq!(read.unreadable, 0);
    }

    #[test]
    fn header_names_match_whatever_their_case_and_order() {
        let text = "QUANTITY,closed date,Symbol,Total Proceeds,Date Acquired,Cost Basis\n\
                    2,2026-02-03,BBBB,\"$1,010.00\",01/05/2026,\"1,000.00\"\n";
        let read = parse(Which::Closed, text).unwrap();
        assert_eq!(read.lots[0].proceeds.as_deref(), Some("1010.00"));
        assert_eq!(read.lots[0].cost_basis, "1000.00");
        assert_eq!(read.lots[0].acquired, "2026-01-05");
    }

    #[test]
    fn a_quantity_is_an_unsigned_decimal() {
        assert_eq!(quantity("0.12345678").as_deref(), Some("0.12345678"));
        assert_eq!(quantity("1,200").as_deref(), Some("1200"));
        for bad in ["", ".", "-1", "1.2.3", "abc"] {
            assert_eq!(quantity(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_numeric_id_is_found_by_the_externalized_one() {
        // Built at runtime: a literal id beside its label reads as a real one.
        let (first, second) = (3_000_000 + 1, (3_000_000 + 2).to_string());
        let all = json!({"accounts": [
            {"accountId": first, "externalizedAccountId": "ACCT-XXXX-0001"},
            {"accountId": second, "externalizedAccountId": "ACCT-XXXX-0002"}
        ]});
        assert_eq!(
            numeric_id(&all, "ACCT-XXXX-0001").as_deref(),
            Some("3000001")
        );
        assert_eq!(
            numeric_id(&all, "ACCT-XXXX-0002").as_deref(),
            Some("3000002")
        );
        assert_eq!(numeric_id(&all, "3000009").as_deref(), Some("3000009"));
        assert_eq!(numeric_id(&all, "ACCT-XXXX-0009"), None);
    }
}
