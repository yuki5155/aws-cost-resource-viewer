//! AWS Cost & Resource Viewer — Tauri commands.
//!
//! Everything is read-only: Cost Explorer (GetCostAndUsage / GetCostForecast), STS GetCallerIdentity,
//! and Describe/List calls for EC2, EBS, Elastic IP, NAT gateway, S3, Lambda and RDS.
//! Credentials come from the standard AWS SDK chain (named profiles, SSO, environment, ...).

pub mod cache;
pub mod cost;
pub mod profiles;
pub mod resources;

use aws_config::{BehaviorVersion, Region, SdkConfig};
use cache::{Cache, Cached};
use chrono::Duration;
use serde::Serialize;
use tauri::{Manager, State};

/// Cost Explorer requests are billed per call, so cost data is kept longer than the inventory.
const COST_TTL_HOURS: i64 = 12;
const RESOURCE_TTL_HOURS: i64 = 1;
const FALLBACK_REGION: &str = "us-east-1";

struct AppState {
    cache: Cache,
}

type CmdResult<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

async fn sdk_config(profile: &Option<String>) -> SdkConfig {
    let mut loader = aws_config::defaults(BehaviorVersion::latest());
    if let Some(p) = profile.as_deref().filter(|p| !p.is_empty()) {
        loader = loader.profile_name(p);
    }
    let conf = loader.load().await;
    if conf.region().is_some() {
        return conf;
    }
    // No region in the profile or environment: global-ish calls still need one.
    let mut loader =
        aws_config::defaults(BehaviorVersion::latest()).region(Region::new(FALLBACK_REGION));
    if let Some(p) = profile.as_deref().filter(|p| !p.is_empty()) {
        loader = loader.profile_name(p);
    }
    loader.load().await
}

fn cache_key(profile: &Option<String>) -> String {
    profile
        .clone()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "default-chain".into())
}

#[tauri::command]
fn list_profiles() -> Vec<String> {
    profiles::list()
}

#[derive(Serialize)]
struct Identity {
    account: String,
    arn: String,
    region: String,
}

#[tauri::command]
async fn identity(profile: Option<String>) -> CmdResult<Identity> {
    let conf = sdk_config(&profile).await;
    let out = aws_sdk_sts::Client::new(&conf)
        .get_caller_identity()
        .send()
        .await
        .map_err(|e| aws_sdk_sts::error::DisplayErrorContext(e).to_string())?;
    Ok(Identity {
        account: out.account().unwrap_or_default().into(),
        arn: out.arn().unwrap_or_default().into(),
        region: conf.region().map(|r| r.to_string()).unwrap_or_default(),
    })
}

#[tauri::command]
async fn list_regions(profile: Option<String>) -> CmdResult<Vec<String>> {
    resources::enabled_regions(&sdk_config(&profile).await)
        .await
        .map_err(err)
}

#[tauri::command]
async fn get_costs(
    state: State<'_, AppState>,
    profile: Option<String>,
    force: bool,
) -> CmdResult<Cached<cost::CostReport>> {
    let key = cache_key(&profile);
    if !force {
        if let Some(hit) = state
            .cache
            .get("cost", &key, Duration::hours(COST_TTL_HOURS))
        {
            return Ok(hit);
        }
    }
    // Cost Explorer dates are UTC.
    let today = chrono::Utc::now().date_naive();
    let report = cost::fetch(&sdk_config(&profile).await, today)
        .await
        .map_err(err)?;
    Ok(state.cache.put("cost", &key, &report))
}

#[tauri::command]
async fn get_resources(
    state: State<'_, AppState>,
    profile: Option<String>,
    regions: Option<Vec<String>>,
    force: bool,
) -> CmdResult<Cached<resources::ResourceReport>> {
    let mut regions = regions.unwrap_or_default();
    regions.sort();
    let key = format!(
        "{}-{}",
        cache_key(&profile),
        if regions.is_empty() {
            "all".into()
        } else {
            regions.join("+")
        }
    );
    if !force {
        if let Some(hit) = state
            .cache
            .get("resources", &key, Duration::hours(RESOURCE_TTL_HOURS))
        {
            return Ok(hit);
        }
    }
    let report = resources::scan(&sdk_config(&profile).await, Some(regions))
        .await
        .map_err(err)?;
    Ok(state.cache.put("resources", &key, &report))
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_cache_dir()?;
            app.manage(AppState {
                cache: Cache::new(dir),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_profiles,
            identity,
            list_regions,
            get_costs,
            get_resources
        ])
        .run(tauri::generate_context!())
        .expect("error while running the application");
}
