//! Fee and split arithmetic in integer cents: the port of
//! `tempest_fastapi_sdk.wallet.money`.
//!
//! Nothing here touches a float. Percentages are **basis points** (1 bp =
//! 0.01 %, so 10 000 bp = 100 %), applied with integer division, which
//! makes every result reproducible and every split add back up to the
//! total.

use std::fmt;

use indexmap::IndexMap;
use serde::Serialize;

/// Basis points in 100 %.
pub const BASIS_POINTS_PER_UNIT: i64 = 10_000;

/// A refused amount or rate: Python's `ValueError`, with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoneyError(pub String);

impl fmt::Display for MoneyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for MoneyError {}

/// The `OpenPix` per-transaction fee schedule, in integer cents:
/// `OpenPixFeeTiers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenPixFeeTiers {
    /// Totals up to this pay `low_tier_cents`.
    pub low_tier_max_cents: i64,
    /// Flat fee of the low tier.
    pub low_tier_cents: i64,
    /// Totals up to this (and above the low tier) pay
    /// `mid_tier_per_mille` of the total.
    pub mid_tier_max_cents: i64,
    /// Rate of the middle tier, per thousand.
    pub mid_tier_per_mille: i64,
    /// Flat fee above the middle tier.
    pub high_tier_cents: i64,
    /// Added to every transaction, on top of the tier.
    pub fixed_cents: i64,
}

/// The schedule both Tempest services charge against today. Ported from
/// `tempest-fastapi-sdk`'s `OPENPIX_FEE_TIERS`.
///
/// Up to R$ 62,50 the fee is R$ 0,50; up to R$ 625,00 it is 0,8 %; above
/// that, R$ 5,00; plus a fixed R$ 1,00 on every transaction. The values
/// are the contract a service negotiated with the provider: pass your own
/// [`OpenPixFeeTiers`] when yours differ.
pub const OPENPIX_FEE_TIERS: OpenPixFeeTiers = OpenPixFeeTiers {
    low_tier_max_cents: 6_250,
    low_tier_cents: 50,
    mid_tier_max_cents: 62_500,
    mid_tier_per_mille: 8,
    high_tier_cents: 500,
    fixed_cents: 100,
};

/// The `OpenPix` fee for a transaction, in cents: tier fee plus
/// `fixed_cents`. The middle tier rounds down.
///
/// ```
/// use tempest_rust_sdk::wallet::{OPENPIX_FEE_TIERS, openpix_fee_cents};
///
/// assert_eq!(openpix_fee_cents(6_250, &OPENPIX_FEE_TIERS), Ok(150));
/// assert_eq!(openpix_fee_cents(10_000, &OPENPIX_FEE_TIERS), Ok(180));
/// assert_eq!(openpix_fee_cents(100_000, &OPENPIX_FEE_TIERS), Ok(600));
/// ```
///
/// # Errors
///
/// [`MoneyError`] when `total_cents` is negative.
pub fn openpix_fee_cents(total_cents: i64, tiers: &OpenPixFeeTiers) -> Result<i64, MoneyError> {
    if total_cents < 0 {
        return Err(MoneyError("total_cents must not be negative".to_owned()));
    }
    let tier_cents: i64 = if total_cents <= tiers.low_tier_max_cents {
        tiers.low_tier_cents
    } else if total_cents <= tiers.mid_tier_max_cents {
        total_cents * tiers.mid_tier_per_mille / 1000
    } else {
        tiers.high_tier_cents
    };
    Ok(tier_cents + tiers.fixed_cents)
}

/// How one transaction total divides between platform, gateway and
/// payees: `NetSplit`.
///
/// `platform_cents + gateway_fee_cents + sum(shares)` equals the total
/// whenever the fees fit inside it; when they do not, `net_cents` is `0`
/// and every share is `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetSplit {
    /// The amount split.
    pub total_cents: i64,
    /// The platform's cut.
    pub platform_cents: i64,
    /// The payment gateway's fee.
    pub gateway_fee_cents: i64,
    /// What is left for the payees.
    pub net_cents: i64,
    /// Each payee's cents, the residual recipient last.
    pub shares: IndexMap<String, i64>,
}

/// Split a transaction total into platform cut, gateway fee and payees.
///
/// The platform takes `platform_bps` of the **gross** total, rounded down;
/// the gateway fee comes off next; every entry of `shares_bps` takes its
/// basis points of the **net**, rounded down; `residual_recipient` takes
/// the rest of the net, so the rounding lands on one known payee instead of
/// disappearing.
///
/// ```
/// use tempest_rust_sdk::wallet::split_net;
///
/// let split = split_net(10_000, 1_000, 180, "producer", &[("affiliate", 3_333)]).unwrap();
/// assert_eq!(split.net_cents, 8_820);
/// assert_eq!(split.shares["affiliate"], 2_939);
/// assert_eq!(split.shares["producer"], 5_881);
/// ```
///
/// # Errors
///
/// [`MoneyError`], with Python's message, when an amount is negative, a
/// basis-point value is out of `0..=10000`, the shares add up to more than
/// 10 000 bp, or `residual_recipient` also appears in `shares_bps`.
pub fn split_net<S: AsRef<str>>(
    total_cents: i64,
    platform_bps: i64,
    gateway_fee_cents: i64,
    residual_recipient: &str,
    shares_bps: &[(S, i64)],
) -> Result<NetSplit, MoneyError> {
    let others: IndexMap<&str, i64> = shares_bps
        .iter()
        .map(|(name, bps)| (name.as_ref(), *bps))
        .collect();
    if total_cents < 0 || gateway_fee_cents < 0 {
        return Err(MoneyError("amounts must not be negative".to_owned()));
    }
    if std::iter::once(platform_bps)
        .chain(others.values().copied())
        .any(|value| !(0..=BASIS_POINTS_PER_UNIT).contains(&value))
    {
        return Err(MoneyError(
            "basis points must be within 0..10000".to_owned(),
        ));
    }
    if others.values().sum::<i64>() > BASIS_POINTS_PER_UNIT {
        return Err(MoneyError(
            "shares_bps add up to more than 10000".to_owned(),
        ));
    }
    if others.contains_key(residual_recipient) {
        return Err(MoneyError(
            "residual_recipient must not appear in shares_bps".to_owned(),
        ));
    }
    let platform_cents: i64 = total_cents * platform_bps / BASIS_POINTS_PER_UNIT;
    let net_cents: i64 = (total_cents - platform_cents - gateway_fee_cents).max(0);
    let mut shares: IndexMap<String, i64> = others
        .iter()
        .map(|(name, bps)| ((*name).to_owned(), net_cents * bps / BASIS_POINTS_PER_UNIT))
        .collect();
    let taken: i64 = shares.values().sum();
    shares.insert(residual_recipient.to_owned(), net_cents - taken);
    Ok(NetSplit {
        total_cents,
        platform_cents,
        gateway_fee_cents,
        net_cents,
        shares,
    })
}
