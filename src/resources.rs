//! Resource inventory across regions (read-only Describe/List calls) and simple findings.

use anyhow::{Context, Result};
use aws_config::{Region, SdkConfig};
use aws_sdk_ec2::primitives::{DateTime, DateTimeFormat};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};

const REGION_CONCURRENCY: usize = 6;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Instance {
    pub region: String,
    pub id: String,
    pub name: Option<String>,
    pub state: String,
    pub instance_type: String,
    pub platform: Option<String>,
    pub launch_time: Option<String>,
    pub public_ip: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Volume {
    pub region: String,
    pub id: String,
    pub size_gb: i32,
    pub volume_type: String,
    pub state: String,
    pub attached_to: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Address {
    pub region: String,
    pub public_ip: String,
    pub allocation_id: Option<String>,
    pub instance_id: Option<String>,
    pub associated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NatGateway {
    pub region: String,
    pub id: String,
    pub state: String,
    pub vpc_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Bucket {
    pub name: String,
    pub region: Option<String>,
    pub created: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Function {
    pub region: String,
    pub name: String,
    pub runtime: Option<String>,
    pub memory_mb: Option<i32>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Database {
    pub region: String,
    pub id: String,
    pub engine: Option<String>,
    pub class: Option<String>,
    pub status: Option<String>,
    pub storage_gb: Option<i32>,
    pub multi_az: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanError {
    pub region: String,
    pub service: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Finding {
    /// "warn" (likely paying for something unused) or "info"
    pub severity: String,
    pub kind: String,
    pub region: String,
    pub resource: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceReport {
    pub generated_at: String,
    pub regions_scanned: Vec<String>,
    pub instances: Vec<Instance>,
    pub volumes: Vec<Volume>,
    pub addresses: Vec<Address>,
    pub nat_gateways: Vec<NatGateway>,
    pub buckets: Vec<Bucket>,
    pub functions: Vec<Function>,
    pub databases: Vec<Database>,
    pub errors: Vec<ScanError>,
    pub findings: Vec<Finding>,
}

fn fmt_time(t: Option<&DateTime>) -> Option<String> {
    t.and_then(|t| t.fmt(DateTimeFormat::DateTime).ok())
}

fn short<E: std::error::Error + 'static>(e: E) -> String {
    let s = aws_sdk_ec2::error::DisplayErrorContext(e).to_string();
    // Keep the UI readable; the first part carries the error code (e.g. AccessDenied / UnauthorizedOperation).
    s.chars().take(300).collect()
}

/// Rules that point at resources that commonly cost money without doing work.
pub fn findings(r: &ResourceReport) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut push = |severity: &str, kind: &str, region: &str, resource: &str, detail: String| {
        out.push(Finding {
            severity: severity.into(),
            kind: kind.into(),
            region: region.into(),
            resource: resource.into(),
            detail,
        });
    };
    for v in &r.volumes {
        if v.state == "available" {
            push(
                "warn",
                "Unattached EBS volume",
                &v.region,
                &v.id,
                format!(
                    "{} GB {} - billed while unattached",
                    v.size_gb, v.volume_type
                ),
            );
        }
    }
    for a in &r.addresses {
        if !a.associated {
            push(
                "warn",
                "Unassociated Elastic IP",
                &a.region,
                &a.public_ip,
                "Public IPv4 addresses are billed even when not associated".into(),
            );
        }
    }
    for i in &r.instances {
        if i.state == "stopped" {
            let gb: i32 = r
                .volumes
                .iter()
                .filter(|v| v.attached_to.as_deref() == Some(i.id.as_str()))
                .map(|v| v.size_gb)
                .sum();
            if gb > 0 {
                push(
                    "info",
                    "Stopped instance with EBS",
                    &i.region,
                    &i.id,
                    format!(
                        "{} {} - {} GB of attached EBS is still billed",
                        i.name.as_deref().unwrap_or("(no name)"),
                        i.instance_type,
                        gb
                    ),
                );
            }
        }
    }
    for n in &r.nat_gateways {
        if n.state == "available" {
            push(
                "info",
                "NAT gateway",
                &n.region,
                &n.id,
                "Billed per hour plus per GB processed".into(),
            );
        }
    }
    for d in &r.databases {
        if d.status.as_deref() == Some("stopped") {
            push(
                "info",
                "Stopped RDS instance",
                &d.region,
                &d.id,
                "Storage is still billed; RDS restarts stopped instances after 7 days".into(),
            );
        }
    }
    out
}

#[derive(Default)]
struct RegionResult {
    instances: Vec<Instance>,
    volumes: Vec<Volume>,
    addresses: Vec<Address>,
    nat_gateways: Vec<NatGateway>,
    functions: Vec<Function>,
    databases: Vec<Database>,
    errors: Vec<ScanError>,
}

async fn scan_region(base: &SdkConfig, region: String) -> RegionResult {
    let mut out = RegionResult::default();
    let err = |service: &str, message: String| ScanError {
        region: region.clone(),
        service: service.into(),
        message,
    };
    let ec2 = aws_sdk_ec2::Client::from_conf(
        aws_sdk_ec2::config::Builder::from(base)
            .region(Region::new(region.clone()))
            .build(),
    );
    let lambda = aws_sdk_lambda::Client::from_conf(
        aws_sdk_lambda::config::Builder::from(base)
            .region(Region::new(region.clone()))
            .build(),
    );
    let rds = aws_sdk_rds::Client::from_conf(
        aws_sdk_rds::config::Builder::from(base)
            .region(Region::new(region.clone()))
            .build(),
    );

    let mut pages = ec2.describe_instances().into_paginator().send();
    while let Some(page) = pages.next().await {
        match page {
            Ok(p) => {
                for i in p.reservations().iter().flat_map(|r| r.instances()) {
                    out.instances.push(Instance {
                        region: region.clone(),
                        id: i.instance_id().unwrap_or_default().into(),
                        name: i
                            .tags()
                            .iter()
                            .find(|t| t.key() == Some("Name"))
                            .and_then(|t| t.value())
                            .map(str::to_string),
                        state: i
                            .state()
                            .and_then(|s| s.name())
                            .map(|n| n.as_str().to_string())
                            .unwrap_or_default(),
                        instance_type: i
                            .instance_type()
                            .map(|t| t.as_str().to_string())
                            .unwrap_or_default(),
                        platform: i.platform_details().map(str::to_string),
                        launch_time: fmt_time(i.launch_time()),
                        public_ip: i.public_ip_address().is_some(),
                    });
                }
            }
            Err(e) => {
                out.errors.push(err("EC2 instances", short(e)));
                break;
            }
        }
    }

    let mut pages = ec2.describe_volumes().into_paginator().send();
    while let Some(page) = pages.next().await {
        match page {
            Ok(p) => {
                for v in p.volumes() {
                    out.volumes.push(Volume {
                        region: region.clone(),
                        id: v.volume_id().unwrap_or_default().into(),
                        size_gb: v.size().unwrap_or(0),
                        volume_type: v
                            .volume_type()
                            .map(|t| t.as_str().to_string())
                            .unwrap_or_default(),
                        state: v
                            .state()
                            .map(|s| s.as_str().to_string())
                            .unwrap_or_default(),
                        attached_to: v
                            .attachments()
                            .first()
                            .and_then(|a| a.instance_id())
                            .map(str::to_string),
                    });
                }
            }
            Err(e) => {
                out.errors.push(err("EBS volumes", short(e)));
                break;
            }
        }
    }

    match ec2.describe_addresses().send().await {
        Ok(p) => {
            for a in p.addresses() {
                out.addresses.push(Address {
                    region: region.clone(),
                    public_ip: a.public_ip().unwrap_or_default().into(),
                    allocation_id: a.allocation_id().map(str::to_string),
                    instance_id: a.instance_id().map(str::to_string),
                    associated: a.association_id().is_some(),
                });
            }
        }
        Err(e) => out.errors.push(err("Elastic IPs", short(e))),
    }

    let mut pages = ec2.describe_nat_gateways().into_paginator().send();
    while let Some(page) = pages.next().await {
        match page {
            Ok(p) => {
                for n in p.nat_gateways() {
                    let state = n
                        .state()
                        .map(|s| s.as_str().to_string())
                        .unwrap_or_default();
                    if state == "deleted" {
                        continue;
                    }
                    out.nat_gateways.push(NatGateway {
                        region: region.clone(),
                        id: n.nat_gateway_id().unwrap_or_default().into(),
                        state,
                        vpc_id: n.vpc_id().map(str::to_string),
                    });
                }
            }
            Err(e) => {
                out.errors.push(err("NAT gateways", short(e)));
                break;
            }
        }
    }

    let mut pages = lambda.list_functions().into_paginator().send();
    while let Some(page) = pages.next().await {
        match page {
            Ok(p) => {
                for f in p.functions() {
                    out.functions.push(Function {
                        region: region.clone(),
                        name: f.function_name().unwrap_or_default().into(),
                        runtime: f.runtime().map(|r| r.as_str().to_string()),
                        memory_mb: f.memory_size(),
                        last_modified: f.last_modified().map(str::to_string),
                    });
                }
            }
            Err(e) => {
                out.errors.push(err("Lambda", short(e)));
                break;
            }
        }
    }

    let mut pages = rds.describe_db_instances().into_paginator().send();
    while let Some(page) = pages.next().await {
        match page {
            Ok(p) => {
                for d in p.db_instances() {
                    out.databases.push(Database {
                        region: region.clone(),
                        id: d.db_instance_identifier().unwrap_or_default().into(),
                        engine: d.engine().map(str::to_string),
                        class: d.db_instance_class().map(str::to_string),
                        status: d.db_instance_status().map(str::to_string),
                        storage_gb: d.allocated_storage(),
                        multi_az: d.multi_az().unwrap_or(false),
                    });
                }
            }
            Err(e) => {
                out.errors.push(err("RDS", short(e)));
                break;
            }
        }
    }
    out
}

/// Regions enabled for the account (opt-in regions that are not enabled are skipped).
pub async fn enabled_regions(base: &SdkConfig) -> Result<Vec<String>> {
    let ec2 = aws_sdk_ec2::Client::new(base);
    let resp = ec2
        .describe_regions()
        .send()
        .await
        .map_err(|e| anyhow::anyhow!(aws_sdk_ec2::error::DisplayErrorContext(e)))
        .context("DescribeRegions")?;
    let mut regions: Vec<String> = resp
        .regions()
        .iter()
        .filter_map(|r| r.region_name().map(str::to_string))
        .collect();
    regions.sort();
    Ok(regions)
}

pub async fn scan(base: &SdkConfig, regions: Option<Vec<String>>) -> Result<ResourceReport> {
    let regions = match regions.filter(|r| !r.is_empty()) {
        Some(r) => r,
        None => enabled_regions(base).await?,
    };
    let mut report = ResourceReport {
        regions_scanned: regions.clone(),
        ..Default::default()
    };

    let results: Vec<RegionResult> = stream::iter(regions)
        .map(|r| scan_region(base, r))
        .buffer_unordered(REGION_CONCURRENCY)
        .collect()
        .await;
    for r in results {
        report.instances.extend(r.instances);
        report.volumes.extend(r.volumes);
        report.addresses.extend(r.addresses);
        report.nat_gateways.extend(r.nat_gateways);
        report.functions.extend(r.functions);
        report.databases.extend(r.databases);
        report.errors.extend(r.errors);
    }

    // S3 is global. ListBuckets only returns each bucket's region when the request is paginated
    // (MaxBuckets / ContinuationToken), so always page through it.
    let s3 = aws_sdk_s3::Client::new(base);
    let mut token: Option<String> = None;
    loop {
        match s3
            .list_buckets()
            .max_buckets(1000)
            .set_continuation_token(token.take())
            .send()
            .await
        {
            Ok(p) => {
                report.buckets.extend(p.buckets().iter().map(|b| {
                    Bucket {
                        name: b.name().unwrap_or_default().into(),
                        region: b.bucket_region().map(str::to_string),
                        created: b
                            .creation_date()
                            .and_then(|t| t.fmt(DateTimeFormat::DateTime).ok()),
                    }
                }));
                token = p.continuation_token().map(str::to_string);
                if token.is_none() {
                    break;
                }
            }
            Err(e) => {
                report.errors.push(ScanError {
                    region: "global".into(),
                    service: "S3".into(),
                    message: short(e),
                });
                break;
            }
        }
    }

    let key = |region: &str, id: &str| (region.to_string(), id.to_string());
    report.instances.sort_by_key(|i| key(&i.region, &i.id));
    report.volumes.sort_by_key(|v| key(&v.region, &v.id));
    report
        .addresses
        .sort_by_key(|a| key(&a.region, &a.public_ip));
    report.functions.sort_by_key(|f| key(&f.region, &f.name));
    report.databases.sort_by_key(|d| key(&d.region, &d.id));
    report.errors.sort_by_key(|e| key(&e.region, &e.service));
    report.findings = findings(&report);
    report.generated_at = chrono::Utc::now().to_rfc3339();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_unused_resources() {
        let r = ResourceReport {
            instances: vec![
                Instance {
                    region: "us-east-1".into(),
                    id: "i-1".into(),
                    state: "stopped".into(),
                    instance_type: "t3.micro".into(),
                    ..Default::default()
                },
                Instance {
                    region: "us-east-1".into(),
                    id: "i-2".into(),
                    state: "running".into(),
                    ..Default::default()
                },
            ],
            volumes: vec![
                Volume {
                    region: "us-east-1".into(),
                    id: "vol-a".into(),
                    size_gb: 8,
                    state: "in-use".into(),
                    attached_to: Some("i-1".into()),
                    ..Default::default()
                },
                Volume {
                    region: "us-east-1".into(),
                    id: "vol-b".into(),
                    size_gb: 20,
                    volume_type: "gp3".into(),
                    state: "available".into(),
                    ..Default::default()
                },
            ],
            addresses: vec![
                Address {
                    region: "eu-west-1".into(),
                    public_ip: "203.0.113.10".into(),
                    associated: false,
                    ..Default::default()
                },
                Address {
                    region: "eu-west-1".into(),
                    public_ip: "203.0.113.11".into(),
                    associated: true,
                    ..Default::default()
                },
            ],
            databases: vec![Database {
                region: "us-east-1".into(),
                id: "db".into(),
                status: Some("available".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let f = findings(&r);
        let kinds: Vec<_> = f
            .iter()
            .map(|x| (x.kind.as_str(), x.resource.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("Unattached EBS volume", "vol-b"),
                ("Unassociated Elastic IP", "203.0.113.10"),
                ("Stopped instance with EBS", "i-1"),
            ]
        );
        assert!(f[2].detail.contains("8 GB"));
    }

    #[test]
    fn nothing_to_flag() {
        assert!(findings(&ResourceReport::default()).is_empty());
    }
}
