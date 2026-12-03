//! Cost Explorer queries and aggregation.
//!
//! Each Cost Explorer API request is billed by AWS (USD 0.01 per request at the time of
//! writing), so a refresh issues exactly three requests and the result is cached by the caller.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use aws_config::SdkConfig;
use aws_sdk_costexplorer::types::{
    DateInterval, Granularity, GroupDefinition, GroupDefinitionType, Metric,
};
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};

pub const METRIC: &str = "UnblendedCost";
const DAILY_DAYS: i64 = 30;
const MONTHS: u32 = 6;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyCost {
    pub date: String,
    pub total: f64,
    pub by_service: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonthlyCost {
    /// YYYY-MM
    pub month: String,
    pub total: f64,
    pub by_service: BTreeMap<String, f64>,
    /// The current month (month to date)
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceCost {
    pub name: String,
    pub month_to_date: f64,
    pub last_month: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostReport {
    pub generated_at: String,
    pub metric: String,
    pub currency: String,
    pub month_to_date: f64,
    pub last_month: f64,
    /// Forecast for the whole current month (actual + forecast), when Cost Explorer can provide one
    pub forecast_month_end: Option<f64>,
    pub daily: Vec<DailyCost>,
    pub monthly: Vec<MonthlyCost>,
    pub services: Vec<ServiceCost>,
}

/// One time bucket as returned by Cost Explorer, grouped by service: (period start, [(service, amount)])
pub type Period = (String, Vec<(String, f64)>);

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).expect("day 1 exists")
}

fn add_months(d: NaiveDate, months: i32) -> NaiveDate {
    let total = d.year() * 12 + d.month0() as i32 + months;
    NaiveDate::from_ymd_opt(total.div_euclid(12), total.rem_euclid(12) as u32 + 1, 1)
        .expect("valid month")
}

/// Pure aggregation, separated from the API calls so it can be tested.
pub fn build_report(
    today: NaiveDate,
    daily: Vec<Period>,
    monthly: Vec<Period>,
    currency: String,
    forecast_rest_of_month: Option<f64>,
    generated_at: String,
) -> CostReport {
    let to_map = |groups: Vec<(String, f64)>| -> BTreeMap<String, f64> {
        let mut m = BTreeMap::new();
        for (k, v) in groups {
            *m.entry(k).or_insert(0.0) += v;
        }
        m
    };
    let this_month = first_of_month(today).format("%Y-%m").to_string();
    let prev_month = add_months(today, -1).format("%Y-%m").to_string();

    let daily: Vec<DailyCost> = daily
        .into_iter()
        .map(|(date, groups)| {
            let by_service = to_map(groups);
            DailyCost {
                date,
                total: by_service.values().sum(),
                by_service,
            }
        })
        .collect();
    let monthly: Vec<MonthlyCost> = monthly
        .into_iter()
        .map(|(start, groups)| {
            let by_service = to_map(groups);
            let month = start.get(..7).unwrap_or(&start).to_string();
            MonthlyCost {
                partial: month == this_month,
                total: by_service.values().sum(),
                month,
                by_service,
            }
        })
        .collect();

    let pick = |m: &str| monthly.iter().find(|x| x.month == m);
    let mtd = pick(&this_month);
    let last = pick(&prev_month);
    let month_to_date = mtd.map_or(0.0, |m| m.total);

    let mut names: Vec<&String> = mtd
        .iter()
        .chain(last.iter())
        .flat_map(|m| m.by_service.keys())
        .collect();
    names.sort();
    names.dedup();
    let mut services: Vec<ServiceCost> = names
        .into_iter()
        .map(|n| ServiceCost {
            name: n.clone(),
            month_to_date: mtd
                .and_then(|m| m.by_service.get(n))
                .copied()
                .unwrap_or(0.0),
            last_month: last
                .and_then(|m| m.by_service.get(n))
                .copied()
                .unwrap_or(0.0),
        })
        .collect();
    services.sort_by(|a, b| {
        b.month_to_date
            .total_cmp(&a.month_to_date)
            .then(b.last_month.total_cmp(&a.last_month))
    });

    CostReport {
        generated_at,
        metric: METRIC.to_string(),
        currency,
        month_to_date,
        last_month: last.map_or(0.0, |m| m.total),
        forecast_month_end: forecast_rest_of_month.map(|f| month_to_date + f),
        daily,
        monthly,
        services,
    }
}

async fn query(
    ce: &aws_sdk_costexplorer::Client,
    start: NaiveDate,
    end: NaiveDate,
    granularity: Granularity,
) -> Result<(Vec<Period>, String)> {
    let interval = DateInterval::builder()
        .start(start.format("%Y-%m-%d").to_string())
        .end(end.format("%Y-%m-%d").to_string())
        .build()?;
    let group = GroupDefinition::builder()
        .r#type(GroupDefinitionType::Dimension)
        .key("SERVICE")
        .build();
    let mut periods: Vec<Period> = Vec::new();
    let mut currency = String::from("USD");
    let mut token: Option<String> = None;
    loop {
        let resp = ce
            .get_cost_and_usage()
            .time_period(interval.clone())
            .granularity(granularity.clone())
            .metrics(METRIC)
            .group_by(group.clone())
            .set_next_page_token(token.take())
            .send()
            .await
            .map_err(|e| anyhow::anyhow!(aws_sdk_costexplorer::error::DisplayErrorContext(e)))
            .context("GetCostAndUsage")?;
        for r in resp.results_by_time() {
            let start = r
                .time_period()
                .map(|p| p.start().to_string())
                .unwrap_or_default();
            let mut groups = Vec::new();
            for g in r.groups() {
                let name = g
                    .keys()
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Unknown".into());
                if let Some(mv) = g.metrics().and_then(|m| m.get(METRIC)) {
                    if let Some(unit) = mv.unit() {
                        currency = unit.to_string();
                    }
                    groups.push((
                        name,
                        mv.amount().and_then(|a| a.parse().ok()).unwrap_or(0.0),
                    ));
                }
            }
            // Pages can split one period's groups; merge with the previous entry if it is the same period.
            match periods.last_mut() {
                Some((s, g)) if *s == start => g.extend(groups),
                _ => periods.push((start, groups)),
            }
        }
        token = resp.next_page_token().map(str::to_string);
        if token.is_none() {
            break;
        }
    }
    Ok((periods, currency))
}

pub async fn fetch(base: &SdkConfig, today: NaiveDate) -> Result<CostReport> {
    // Cost Explorer is served from us-east-1 regardless of where resources live.
    let conf = aws_sdk_costexplorer::config::Builder::from(base)
        .region(aws_config::Region::new("us-east-1"))
        .build();
    let ce = aws_sdk_costexplorer::Client::from_conf(conf);
    let tomorrow = today + Duration::days(1);
    let month_end = add_months(today, 1);

    let (daily, monthly, forecast) = tokio::join!(
        query(
            &ce,
            today - Duration::days(DAILY_DAYS),
            tomorrow,
            Granularity::Daily
        ),
        query(
            &ce,
            add_months(today, -(MONTHS as i32)),
            tomorrow,
            Granularity::Monthly
        ),
        async {
            if tomorrow >= month_end {
                return None; // last day of the month: nothing left to forecast
            }
            let interval = DateInterval::builder()
                .start(tomorrow.format("%Y-%m-%d").to_string())
                .end(month_end.format("%Y-%m-%d").to_string())
                .build()
                .ok()?;
            // Fails when there is not enough history; the forecast is optional.
            let resp = ce
                .get_cost_forecast()
                .time_period(interval)
                .metric(Metric::UnblendedCost)
                .granularity(Granularity::Monthly)
                .send()
                .await
                .ok()?;
            resp.total()?.amount()?.parse::<f64>().ok()
        }
    );
    let (daily, currency) = daily?;
    let (monthly, _) = monthly?;
    Ok(build_report(
        today,
        daily,
        monthly,
        currency,
        forecast,
        chrono::Utc::now().to_rfc3339(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn month_arithmetic() {
        assert_eq!(add_months(d("2026-01-15"), -1), d("2025-12-01"));
        assert_eq!(add_months(d("2026-12-31"), 1), d("2027-01-01"));
        assert_eq!(add_months(d("2026-03-31"), -6), d("2025-09-01"));
    }

    #[test]
    fn aggregates_months_and_services() {
        let monthly = vec![
            (
                "2026-11-01".into(),
                vec![("Amazon EC2".into(), 10.0), ("Amazon S3".into(), 1.0)],
            ),
            (
                "2026-12-01".into(),
                vec![
                    ("Amazon EC2".into(), 4.0),
                    ("AWS Lambda".into(), 0.5),
                    ("Amazon EC2".into(), 1.0),
                ],
            ),
        ];
        let daily = vec![(
            "2026-12-01".into(),
            vec![("Amazon EC2".into(), 2.0), ("AWS Lambda".into(), 0.25)],
        )];
        let r = build_report(
            d("2026-12-03"),
            daily,
            monthly,
            "USD".into(),
            Some(20.0),
            "t".into(),
        );
        assert_eq!(r.month_to_date, 5.5);
        assert_eq!(r.last_month, 11.0);
        assert_eq!(r.forecast_month_end, Some(25.5));
        assert!(r.monthly[1].partial && !r.monthly[0].partial);
        assert_eq!(r.daily[0].total, 2.25);
        let names: Vec<_> = r.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["Amazon EC2", "AWS Lambda", "Amazon S3"]);
        assert_eq!(r.services[2].month_to_date, 0.0);
        assert_eq!(r.services[2].last_month, 1.0);
    }

    #[test]
    fn missing_months_are_zero() {
        let r = build_report(
            d("2026-12-03"),
            vec![],
            vec![],
            "USD".into(),
            None,
            "t".into(),
        );
        assert_eq!((r.month_to_date, r.last_month), (0.0, 0.0));
        assert!(r.forecast_month_end.is_none() && r.services.is_empty());
    }
}
