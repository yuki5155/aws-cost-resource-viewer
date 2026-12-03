# AWS Cost & Resource Viewer

A small, read-only desktop app (Rust + [Tauri 2](https://tauri.app)) that shows what your AWS account costs and what is running in it.

- **Costs** (Cost Explorer): month to date, month-end forecast, last month, daily cost for the last 30 days stacked by service, monthly trend for the last 6 months, and a per-service table.
- **Resources** (all enabled regions, scanned in parallel): EC2 instances, EBS volumes, Elastic IPs, NAT gateways, S3 buckets, Lambda functions and RDS instances.
- **Findings**: simple rules for things that commonly cost money without doing work — unattached EBS volumes, unassociated Elastic IPs, stopped instances that still carry EBS, NAT gateways, stopped RDS instances.
- Works with any credentials the AWS SDK understands (named profiles, IAM Identity Center / SSO, environment variables). Switch profiles from the header.

It never creates, modifies or deletes anything.

## Cost Explorer pricing

AWS charges for Cost Explorer API requests (USD 0.01 per request at the time of writing). A cost refresh makes **3 requests** (daily, monthly, forecast). Results are cached locally for 12 hours and only refreshed when the cache expires or you press **Refresh costs**. Resource scans use free Describe/List APIs and are cached for 1 hour.

## Required permissions

The app only needs read access. A minimal IAM policy:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "ce:GetCostAndUsage",
        "ce:GetCostForecast",
        "sts:GetCallerIdentity",
        "ec2:DescribeRegions",
        "ec2:DescribeInstances",
        "ec2:DescribeVolumes",
        "ec2:DescribeAddresses",
        "ec2:DescribeNatGateways",
        "s3:ListAllMyBuckets",
        "lambda:ListFunctions",
        "rds:DescribeDBInstances"
      ],
      "Resource": "*"
    }
  ]
}
```

Cost Explorer must be enabled for the account (Billing console → Cost Explorer). Missing permissions do not stop the app; they show up under **Findings → Scan errors**.

## Build and run

Requirements: [Rust](https://rustup.rs) (stable), Node.js (only for the Tauri CLI), and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS.

```bash
npm install
npm run dev      # run in development
npm run build    # build installers into target/release/bundle/
```

On macOS the app bundle is created at `target/release/bundle/macos/AWS Cost & Resource Viewer.app`.

Tests:

```bash
cargo test
```

## Privacy

- Credentials are read by the AWS SDK on your machine; the app does not store them.
- Data goes only to AWS APIs. Nothing is sent anywhere else.
- Cached reports (JSON) are stored in the OS cache directory for the app (for example `~/Library/Caches/io.github.yuki5155.aws-cost-resource-viewer` on macOS). Delete that folder to clear them.

## Limitations

- Costs use the `UnblendedCost` metric grouped by service. Amortized costs, tags and linked accounts are not broken down.
- Findings are heuristics, not recommendations. Check before deleting anything.
- Only the resource types listed above are scanned.

## License

[MIT](LICENSE)
