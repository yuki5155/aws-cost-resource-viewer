//! Headless summary using the same backend as the app.
//!
//!     cargo run --example report -- [--profile NAME] [--no-cost] [--region us-east-1 ...]
//!
//! `--no-cost` skips Cost Explorer (its API requests are billed).

use acrv::{cost, resources};
use aws_config::BehaviorVersion;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let regions: Vec<String> = args
        .windows(2)
        .filter(|w| w[0] == "--region")
        .map(|w| w[1].clone())
        .collect();

    let mut loader = aws_config::defaults(BehaviorVersion::latest());
    if let Some(p) = value("--profile") {
        loader = loader.profile_name(p);
    }
    let mut conf = loader.load().await;
    if conf.region().is_none() {
        conf = conf
            .into_builder()
            .region(aws_config::Region::new("us-east-1"))
            .build();
    }

    if !args.iter().any(|a| a == "--no-cost") {
        let c = cost::fetch(&conf, chrono::Utc::now().date_naive()).await?;
        println!("== Costs ({}, {})", c.metric, c.currency);
        println!("month to date : {:.2}", c.month_to_date);
        println!(
            "forecast      : {}",
            c.forecast_month_end
                .map_or("n/a".into(), |f| format!("{f:.2}"))
        );
        println!("last month    : {:.2}", c.last_month);
        println!(
            "daily points  : {}, months: {}",
            c.daily.len(),
            c.monthly.len()
        );
        for s in c.services.iter().take(5) {
            println!(
                "  {:<40} mtd {:>10.2}  last {:>10.2}",
                s.name, s.month_to_date, s.last_month
            );
        }
    }

    let r = resources::scan(&conf, Some(regions)).await?;
    println!("== Resources ({} regions)", r.regions_scanned.len());
    println!(
        "instances {} / volumes {} / elastic ips {} / nat gateways {} / buckets {} / lambda {} / rds {}",
        r.instances.len(), r.volumes.len(), r.addresses.len(), r.nat_gateways.len(),
        r.buckets.len(), r.functions.len(), r.databases.len()
    );
    println!(
        "findings {} / scan errors {}",
        r.findings.len(),
        r.errors.len()
    );
    for f in &r.findings {
        println!("  [{}] {} {} {}", f.severity, f.kind, f.region, f.detail);
    }
    for e in r.errors.iter().take(5) {
        println!(
            "  error {} {}: {}",
            e.region,
            e.service,
            e.message.chars().take(120).collect::<String>()
        );
    }
    Ok(())
}
