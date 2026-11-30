#!/usr/bin/env python3
"""Archive GitHub repository traffic metrics beyond GitHub's 14-day retention window.

Fetches clones (daily & weekly), views (daily & weekly), popular referrers, and
popular paths from the GitHub REST API, merges them into cumulative JSON and CSV
archives, and generates a monthly and all-time Markdown report.
"""

from __future__ import annotations

import argparse
import csv
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sys
from typing import Any
import urllib.error
import urllib.request

API_VERSION = "2022-11-28"
DEFAULT_API_BASE = "https://api.github.com"


class TrafficFetchError(RuntimeError):
    """Raised when querying the GitHub Traffic API fails or configuration is missing."""


@dataclass(frozen=True)
class TrafficPaths:
    """Output file layout inside the traffic archive branch directory."""

    root: Path

    @property
    def data_dir(self) -> Path:
        return self.root / "data"

    @property
    def csv_dir(self) -> Path:
        return self.root / "csv"

    @property
    def daily_json(self) -> Path:
        return self.data_dir / "daily_traffic.json"

    @property
    def weekly_json(self) -> Path:
        return self.data_dir / "weekly_traffic.json"

    @property
    def referrers_json(self) -> Path:
        return self.data_dir / "referrers_snapshots.json"

    @property
    def paths_json(self) -> Path:
        return self.data_dir / "paths_snapshots.json"

    @property
    def monthly_json(self) -> Path:
        return self.data_dir / "monthly_summary.json"

    @property
    def metadata_json(self) -> Path:
        return self.data_dir / "metadata.json"

    @property
    def daily_csv(self) -> Path:
        return self.csv_dir / "daily_traffic.csv"

    @property
    def weekly_csv(self) -> Path:
        return self.csv_dir / "weekly_traffic.csv"

    @property
    def monthly_csv(self) -> Path:
        return self.csv_dir / "monthly_traffic.csv"

    @property
    def referrers_csv(self) -> Path:
        return self.csv_dir / "referrers_snapshots.csv"

    @property
    def paths_csv(self) -> Path:
        return self.csv_dir / "paths_snapshots.csv"

    @property
    def readme_md(self) -> Path:
        return self.root / "README.md"


class GitHubTrafficClient:
    """Minimal zero-dependency client for GitHub repository traffic endpoints."""

    def __init__(
        self,
        repo: str,
        token: str,
        api_base: str = DEFAULT_API_BASE,
        timeout: int = 30,
    ) -> None:
        if "/" not in repo or repo.count("/") != 1:
            raise TrafficFetchError(f"Invalid repository slug '{repo}'. Expected 'owner/repo'.")
        if not token.strip():
            raise TrafficFetchError(
                "Missing TRAFFIC_PAT token. GitHub's default GITHUB_TOKEN cannot read "
                "Traffic endpoints (403 Forbidden). Create a Fine-Grained PAT with "
                "Administration: Read-only and Metadata: Read-only on this repository, "
                "and add it as repository secret TRAFFIC_PAT."
            )
        self.repo = repo.strip()
        self.token = token.strip()
        self.api_base = api_base.rstrip("/")
        self.timeout = timeout

    def fetch_json(self, suffix: str) -> Any:
        url = f"{self.api_base}/repos/{self.repo}/traffic/{suffix.lstrip('/')}"
        request = urllib.request.Request(
            url,
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {self.token}",
                "X-GitHub-Api-Version": API_VERSION,
                "User-Agent": "smartconnect-traffic-archiver/1.0",
            },
            method="GET",
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                return json.loads(response.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            body = exc.read().decode("utf-8", errors="replace").strip()
            if exc.code in (401, 403):
                raise TrafficFetchError(
                    f"GitHub API returned HTTP {exc.code} for {url}. "
                    "Ensure secret TRAFFIC_PAT is a valid PAT with 'Administration: Read-only' "
                    "and 'Metadata: Read-only' permissions for this repository. "
                    f"Response: {body}"
                ) from exc
            raise TrafficFetchError(
                f"GitHub API returned HTTP {exc.code} for {url}: {body}"
            ) from exc
        except urllib.error.URLError as exc:
            raise TrafficFetchError(f"Network error requesting {url}: {exc.reason}") from exc

    def fetch_all(self) -> dict[str, Any]:
        return {
            "clones_daily": self.fetch_json("clones?per=day"),
            "clones_weekly": self.fetch_json("clones?per=week"),
            "views_daily": self.fetch_json("views?per=day"),
            "views_weekly": self.fetch_json("views?per=week"),
            "referrers": self.fetch_json("popular/referrers"),
            "paths": self.fetch_json("popular/paths"),
        }


def normalize_bucket_date(timestamp: str) -> str:
    """Convert an ISO-8601 UTC timestamp like '2026-11-23T00:00:00Z' to '2026-11-23'."""
    date_part = timestamp.strip()[:10]
    datetime.strptime(date_part, "%Y-%m-%d")
    return date_part


def _copy_bucket_map(existing: dict[str, dict[str, int]]) -> dict[str, dict[str, int]]:
    return {
        date: {
            "clones": int(values.get("clones", 0)),
            "unique_cloners": int(values.get("unique_cloners", 0)),
            "views": int(values.get("views", 0)),
            "unique_visitors": int(values.get("unique_visitors", 0)),
        }
        for date, values in existing.items()
    }


def merge_bucket_series(
    existing: dict[str, dict[str, int]],
    clones_payload: dict[str, Any],
    views_payload: dict[str, Any],
) -> dict[str, dict[str, int]]:
    """Merge newly fetched daily or weekly clone/view buckets into the historical map.

    GitHub's latest day/week bucket updates throughout the UTC day, so matching
    dates present in the new payload overwrite prior partial values while older
    archived dates outside the 14-day window are preserved permanently.
    """
    merged = _copy_bucket_map(existing)

    for entry in clones_payload.get("clones", []):
        date_key = normalize_bucket_date(entry["timestamp"])
        row = merged.setdefault(
            date_key,
            {"clones": 0, "unique_cloners": 0, "views": 0, "unique_visitors": 0},
        )
        row["clones"] = int(entry.get("count", 0))
        row["unique_cloners"] = int(entry.get("uniques", 0))

    for entry in views_payload.get("views", []):
        date_key = normalize_bucket_date(entry["timestamp"])
        row = merged.setdefault(
            date_key,
            {"clones": 0, "unique_cloners": 0, "views": 0, "unique_visitors": 0},
        )
        row["views"] = int(entry.get("count", 0))
        row["unique_visitors"] = int(entry.get("uniques", 0))

    return dict(sorted(merged.items(), key=lambda item: item[0]))


def merge_snapshot_series(
    existing: dict[str, list[dict[str, Any]]],
    snapshot_date: str,
    entries: list[dict[str, Any]],
    fields: tuple[str, ...],
) -> dict[str, list[dict[str, Any]]]:
    """Store a dated 14-day rolling snapshot for popular referrers or content paths."""
    datetime.strptime(snapshot_date, "%Y-%m-%d")
    merged: dict[str, list[dict[str, Any]]] = {
        date: [dict(item) for item in items] for date, items in existing.items()
    }

    normalized_entries: list[dict[str, Any]] = []
    for entry in entries:
        item: dict[str, Any] = {}
        for field in fields:
            value = entry.get(field, "")
            item[field] = int(value) if field in ("count", "uniques") else str(value)
        normalized_entries.append(item)

    merged[snapshot_date] = normalized_entries
    return dict(sorted(merged.items(), key=lambda item: item[0]))


def compute_monthly_summary(
    daily_records: dict[str, dict[str, int]],
) -> dict[str, dict[str, Any]]:
    """Aggregate daily traffic records into per-month rollups keyed by 'YYYY-MM'."""
    monthly: dict[str, dict[str, Any]] = {}

    for date_key, values in sorted(daily_records.items()):
        month_key = date_key[:7]
        bucket = monthly.setdefault(
            month_key,
            {
                "clones": 0,
                "sum_daily_unique_cloners": 0,
                "views": 0,
                "sum_daily_unique_visitors": 0,
                "days_recorded": 0,
                "peak_clones": -1,
                "peak_clones_date": None,
                "peak_views": -1,
                "peak_views_date": None,
            },
        )
        clones = int(values.get("clones", 0))
        unique_cloners = int(values.get("unique_cloners", 0))
        views = int(values.get("views", 0))
        unique_visitors = int(values.get("unique_visitors", 0))

        bucket["clones"] += clones
        bucket["sum_daily_unique_cloners"] += unique_cloners
        bucket["views"] += views
        bucket["sum_daily_unique_visitors"] += unique_visitors
        bucket["days_recorded"] += 1

        if clones > bucket["peak_clones"]:
            bucket["peak_clones"] = clones
            bucket["peak_clones_date"] = date_key
        if views > bucket["peak_views"]:
            bucket["peak_views"] = views
            bucket["peak_views_date"] = date_key

    return dict(sorted(monthly.items(), key=lambda item: item[0]))


def compute_all_time_summary(
    daily_records: dict[str, dict[str, int]],
    weekly_records: dict[str, dict[str, int]],
    monthly_summary: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    """Compute cumulative all-time statistics from archived daily and weekly records."""
    sorted_dates = sorted(daily_records.keys())
    total_clones = sum(int(v.get("clones", 0)) for v in daily_records.values())
    total_views = sum(int(v.get("views", 0)) for v in daily_records.values())
    sum_daily_unique_cloners = sum(
        int(v.get("unique_cloners", 0)) for v in daily_records.values()
    )
    sum_daily_unique_visitors = sum(
        int(v.get("unique_visitors", 0)) for v in daily_records.values()
    )

    peak_clones_date: str | None = None
    peak_clones = 0
    peak_views_date: str | None = None
    peak_views = 0

    for date_key in sorted_dates:
        row = daily_records[date_key]
        if peak_clones_date is None or row["clones"] > peak_clones:
            peak_clones = row["clones"]
            peak_clones_date = date_key
        if peak_views_date is None or row["views"] > peak_views:
            peak_views = row["views"]
            peak_views_date = date_key

    return {
        "first_date": sorted_dates[0] if sorted_dates else None,
        "last_date": sorted_dates[-1] if sorted_dates else None,
        "days_recorded": len(sorted_dates),
        "weeks_recorded": len(weekly_records),
        "months_recorded": len(monthly_summary),
        "total_clones": total_clones,
        "total_views": total_views,
        "sum_daily_unique_cloners": sum_daily_unique_cloners,
        "sum_daily_unique_visitors": sum_daily_unique_visitors,
        "peak_clones": peak_clones,
        "peak_clones_date": peak_clones_date,
        "peak_views": peak_views,
        "peak_views_date": peak_views_date,
    }


def _sanitize_md_cell(value: Any) -> str:
    text = str(value).replace("\r", " ").replace("\n", " ").replace("|", "\\|").strip()
    return text or "-"


def _format_peak(count: int, date_key: str | None) -> str:
    if not date_key:
        return "-"
    return f"{count:,} ({date_key})"


def render_markdown_report(
    repo: str,
    metadata: dict[str, Any],
    monthly_summary: dict[str, dict[str, Any]],
    weekly_records: dict[str, dict[str, int]],
    daily_records: dict[str, dict[str, int]],
    referrers_snapshots: dict[str, list[dict[str, Any]]],
    paths_snapshots: dict[str, list[dict[str, Any]]],
) -> str:
    """Render a GitHub-flavored Markdown report with all-time, monthly, weekly, and daily views."""
    totals = metadata["all_time"]
    snapshot_date = metadata["last_snapshot_date"]

    lines: list[str] = [
        f"# Traffic Archive — `{repo}`",
        "",
        f"Last snapshot date (UTC): **{snapshot_date}**",
        "",
        "> **How these numbers work:** GitHub retains raw traffic for only 14 rolling days. "
        "This branch archives daily & weekly snapshots so **total clones and views** accumulate "
        "accurately across months and all-time. GitHub does not expose individual user IDs, so "
        "`Unique Cloners` / `Unique Visitors` are deduplicated within each UTC day (in daily tables) "
        "or each UTC week (in weekly tables); monthly/all-time unique sums are upper bounds across days. "
        "Popular referrers and paths are 14-day rolling snapshots and should not be summed across consecutive days.",
        "",
        "## All-Time Summary",
        "",
        "| Metric | Value |",
        "| --- | ---: |",
        f"| Tracking span (UTC) | `{totals['first_date'] or '-'}` → `{totals['last_date'] or '-'}` |",
        f"| Days recorded | {totals['days_recorded']:,} |",
        f"| Total clones | **{totals['total_clones']:,}** |",
        f"| Total views | **{totals['total_views']:,}** |",
        f"| Sum of daily unique cloners | {totals['sum_daily_unique_cloners']:,} |",
        f"| Sum of daily unique visitors | {totals['sum_daily_unique_visitors']:,} |",
        f"| Peak daily clones | {_format_peak(totals['peak_clones'], totals['peak_clones_date'])} |",
        f"| Peak daily views | {_format_peak(totals['peak_views'], totals['peak_views_date'])} |",
        "",
        "## Monthly Breakdown",
        "",
    ]

    if monthly_summary:
        lines.extend(
            [
                "| Month | Clones | Views | Days | Sum Daily Unique Cloners | Sum Daily Unique Visitors | Peak Clones Day |",
                "| --- | ---: | ---: | ---: | ---: | ---: | --- |",
            ]
        )
        for month_key in sorted(monthly_summary.keys(), reverse=True):
            m = monthly_summary[month_key]
            lines.append(
                f"| `{month_key}` | {m['clones']:,} | {m['views']:,} | {m['days_recorded']:,} | "
                f"{m['sum_daily_unique_cloners']:,} | {m['sum_daily_unique_visitors']:,} | "
                f"{_format_peak(m['peak_clones'], m['peak_clones_date'])} |"
            )
    else:
        lines.append("_No monthly data recorded yet._")

    lines.extend(["", "## Weekly Breakdown (Last 16 Weeks)", ""])
    if weekly_records:
        lines.extend(
            [
                "| Week Starting (UTC) | Clones | Unique Cloners (Weekly) | Views | Unique Visitors (Weekly) |",
                "| --- | ---: | ---: | ---: | ---: |",
            ]
        )
        for week_key in sorted(weekly_records.keys(), reverse=True)[:16]:
            w = weekly_records[week_key]
            lines.append(
                f"| `{week_key}` | {w['clones']:,} | {w['unique_cloners']:,} | "
                f"{w['views']:,} | {w['unique_visitors']:,} |"
            )
        lines.extend(["", "Full weekly CSV: [`csv/weekly_traffic.csv`](csv/weekly_traffic.csv)"])
    else:
        lines.append("_No weekly data recorded yet._")

    lines.extend(["", "## Recent Daily Traffic (Last 30 Days)", ""])
    if daily_records:
        lines.extend(
            [
                "| Date (UTC) | Clones | Unique Cloners | Views | Unique Visitors |",
                "| --- | ---: | ---: | ---: | ---: |",
            ]
        )
        for date_key in sorted(daily_records.keys(), reverse=True)[:30]:
            d = daily_records[date_key]
            lines.append(
                f"| `{date_key}` | {d['clones']:,} | {d['unique_cloners']:,} | "
                f"{d['views']:,} | {d['unique_visitors']:,} |"
            )
        lines.extend(["", "Full daily CSV: [`csv/daily_traffic.csv`](csv/daily_traffic.csv)"])
    else:
        lines.append("_No daily data recorded yet._")

    latest_ref_date = max(referrers_snapshots.keys()) if referrers_snapshots else None
    lines.extend(
        [
            "",
            f"## Latest Top Referrers (14-Day Window as of `{latest_ref_date or '-'}`)",
            "",
        ]
    )
    if latest_ref_date and referrers_snapshots[latest_ref_date]:
        lines.extend(
            [
                "| Referrer | Views | Unique Visitors |",
                "| --- | ---: | ---: |",
            ]
        )
        for item in referrers_snapshots[latest_ref_date]:
            lines.append(
                f"| {_sanitize_md_cell(item['referrer'])} | {int(item['count']):,} | {int(item['uniques']):,} |"
            )
    else:
        lines.append("_No referrers recorded in the current 14-day window._")

    latest_path_date = max(paths_snapshots.keys()) if paths_snapshots else None
    lines.extend(
        [
            "",
            f"## Latest Top Content Paths (14-Day Window as of `{latest_path_date or '-'}`)",
            "",
        ]
    )
    if latest_path_date and paths_snapshots[latest_path_date]:
        lines.extend(
            [
                "| Path | Title | Views | Unique Visitors |",
                "| --- | --- | ---: | ---: |",
            ]
        )
        for item in paths_snapshots[latest_path_date]:
            lines.append(
                f"| `{_sanitize_md_cell(item['path'])}` | {_sanitize_md_cell(item['title'])} | "
                f"{int(item['count']):,} | {int(item['uniques']):,} |"
            )
    else:
        lines.append("_No popular paths recorded in the current 14-day window._")

    lines.extend(
        [
            "",
            "## Archive Files",
            "",
            "- [`data/daily_traffic.json`](data/daily_traffic.json) & [`csv/daily_traffic.csv`](csv/daily_traffic.csv)",
            "- [`data/monthly_summary.json`](data/monthly_summary.json) & [`csv/monthly_traffic.csv`](csv/monthly_traffic.csv)",
            "- [`data/weekly_traffic.json`](data/weekly_traffic.json) & [`csv/weekly_traffic.csv`](csv/weekly_traffic.csv)",
            "- [`data/referrers_snapshots.json`](data/referrers_snapshots.json) & [`csv/referrers_snapshots.csv`](csv/referrers_snapshots.csv)",
            "- [`data/paths_snapshots.json`](data/paths_snapshots.json) & [`csv/paths_snapshots.csv`](csv/paths_snapshots.csv)",
            "",
        ]
    )
    return "\n".join(lines)


def _load_json_dict(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {}
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"Expected JSON object in {path}, got {type(data).__name__}")
    return data


def _write_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def _write_csv(path: Path, headers: list[str], rows: list[list[Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(headers)
        writer.writerows(rows)


def archive_traffic(
    repo: str,
    output_dir: Path,
    payloads: dict[str, Any],
    snapshot_date: str,
) -> str:
    """Merge API payloads with existing archive files on disk and return the Markdown report."""
    paths = TrafficPaths(output_dir)

    existing_daily = _load_json_dict(paths.daily_json)
    existing_weekly = _load_json_dict(paths.weekly_json)
    existing_referrers = _load_json_dict(paths.referrers_json)
    existing_paths = _load_json_dict(paths.paths_json)

    daily_records = merge_bucket_series(
        existing_daily,
        payloads["clones_daily"],
        payloads["views_daily"],
    )
    weekly_records = merge_bucket_series(
        existing_weekly,
        payloads["clones_weekly"],
        payloads["views_weekly"],
    )
    referrers_snapshots = merge_snapshot_series(
        existing_referrers,
        snapshot_date,
        payloads["referrers"],
        ("referrer", "count", "uniques"),
    )
    paths_snapshots = merge_snapshot_series(
        existing_paths,
        snapshot_date,
        payloads["paths"],
        ("path", "title", "count", "uniques"),
    )

    monthly_summary = compute_monthly_summary(daily_records)
    all_time = compute_all_time_summary(daily_records, weekly_records, monthly_summary)

    metadata = {
        "repository": repo,
        "last_snapshot_date": snapshot_date,
        "all_time": all_time,
    }

    report_md = render_markdown_report(
        repo=repo,
        metadata=metadata,
        monthly_summary=monthly_summary,
        weekly_records=weekly_records,
        daily_records=daily_records,
        referrers_snapshots=referrers_snapshots,
        paths_snapshots=paths_snapshots,
    )

    _write_json(paths.daily_json, daily_records)
    _write_json(paths.weekly_json, weekly_records)
    _write_json(paths.referrers_json, referrers_snapshots)
    _write_json(paths.paths_json, paths_snapshots)
    _write_json(paths.monthly_json, monthly_summary)
    _write_json(paths.metadata_json, metadata)

    _write_csv(
        paths.daily_csv,
        ["date", "clones", "unique_cloners", "views", "unique_visitors"],
        [
            [
                date_key,
                row["clones"],
                row["unique_cloners"],
                row["views"],
                row["unique_visitors"],
            ]
            for date_key, row in daily_records.items()
        ],
    )
    _write_csv(
        paths.weekly_csv,
        ["week_start", "clones", "unique_cloners", "views", "unique_visitors"],
        [
            [
                week_key,
                row["clones"],
                row["unique_cloners"],
                row["views"],
                row["unique_visitors"],
            ]
            for week_key, row in weekly_records.items()
        ],
    )
    _write_csv(
        paths.monthly_csv,
        [
            "month",
            "clones",
            "sum_daily_unique_cloners",
            "views",
            "sum_daily_unique_visitors",
            "days_recorded",
            "peak_clones_date",
            "peak_clones",
            "peak_views_date",
            "peak_views",
        ],
        [
            [
                month_key,
                row["clones"],
                row["sum_daily_unique_cloners"],
                row["views"],
                row["sum_daily_unique_visitors"],
                row["days_recorded"],
                row["peak_clones_date"] or "",
                row["peak_clones"] if row["peak_clones"] >= 0 else 0,
                row["peak_views_date"] or "",
                row["peak_views"] if row["peak_views"] >= 0 else 0,
            ]
            for month_key, row in monthly_summary.items()
        ],
    )
    _write_csv(
        paths.referrers_csv,
        ["snapshot_date", "referrer", "count", "uniques"],
        [
            [snap_date, item["referrer"], item["count"], item["uniques"]]
            for snap_date, items in referrers_snapshots.items()
            for item in items
        ],
    )
    _write_csv(
        paths.paths_csv,
        ["snapshot_date", "path", "title", "count", "uniques"],
        [
            [snap_date, item["path"], item["title"], item["count"], item["uniques"]]
            for snap_date, items in paths_snapshots.items()
            for item in items
        ],
    )

    paths.readme_md.parent.mkdir(parents=True, exist_ok=True)
    paths.readme_md.write_text(report_md, encoding="utf-8")
    return report_md


def _load_payloads_from_dir(input_dir: Path) -> dict[str, Any]:
    mapping = {
        "clones_daily": "clones_daily.json",
        "clones_weekly": "clones_weekly.json",
        "views_daily": "views_daily.json",
        "views_weekly": "views_weekly.json",
        "referrers": "referrers.json",
        "paths": "paths.json",
    }
    return {
        key: json.loads((input_dir / filename).read_text(encoding="utf-8"))
        for key, filename in mapping.items()
    }


def _append_step_summary(text: str) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY", "").strip()
    if summary_path:
        with Path(summary_path).open("a", encoding="utf-8") as handle:
            handle.write(text.rstrip() + "\n")


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo",
        default=os.environ.get("GITHUB_REPOSITORY", ""),
        help="GitHub repository slug ('owner/repo'). Defaults to GITHUB_REPOSITORY.",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        required=True,
        help="Directory checked out to the traffic-data archive branch.",
    )
    parser.add_argument(
        "--snapshot-date",
        default=datetime.now(timezone.utc).strftime("%Y-%m-%d"),
        help="UTC snapshot date YYYY-MM-DD for referrers/paths snapshots.",
    )
    parser.add_argument(
        "--input-dir",
        type=Path,
        default=None,
        help="Optional local JSON fixture directory instead of querying the GitHub API.",
    )
    parser.add_argument(
        "--write-step-summary",
        action="store_true",
        help="Write the generated Markdown report (or setup error) to GITHUB_STEP_SUMMARY.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        datetime.strptime(args.snapshot_date, "%Y-%m-%d")
        if args.input_dir is not None:
            if not args.repo:
                raise TrafficFetchError("--repo is required when using --input-dir.")
            payloads = _load_payloads_from_dir(args.input_dir)
        else:
            token = os.environ.get("TRAFFIC_PAT", "")
            client = GitHubTrafficClient(repo=args.repo, token=token)
            payloads = client.fetch_all()

        report_md = archive_traffic(
            repo=args.repo,
            output_dir=args.output_dir,
            payloads=payloads,
            snapshot_date=args.snapshot_date,
        )
        if args.write_step_summary:
            _append_step_summary(report_md)
        return 0
    except TrafficFetchError as exc:
        print(f"Error: {exc}", file=sys.stderr)
        if args.write_step_summary:
            _append_step_summary(
                "### Traffic Archive Failed\n\n"
                f"`{exc}`\n\n"
                "#### One-time setup required\n"
                "1. Create a **Fine-Grained Personal Access Token** scoped to this repository with "
                "**Administration: Read-only** and **Metadata: Read-only**.\n"
                "2. Add it under **Settings → Secrets and variables → Actions** as `TRAFFIC_PAT`.\n"
                "3. Re-run this workflow via **Actions → Archive GitHub Traffic → Run workflow**.\n"
            )
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
