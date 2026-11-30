#!/usr/bin/env python3
"""Unit tests for .github/scripts/archive_traffic.py."""

from __future__ import annotations

import csv
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import sys
import tempfile
import threading
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import archive_traffic as at  # noqa: E402


class ArchiveTrafficTests(unittest.TestCase):
    def test_merge_preserves_expired_days_and_updates_recent_days(self) -> None:
        existing = {
            "2026-11-01": {
                "clones": 15,
                "unique_cloners": 9,
                "views": 120,
                "unique_visitors": 75,
            },
            "2026-11-29": {
                "clones": 5,
                "unique_cloners": 3,
                "views": 20,
                "unique_visitors": 14,
            },
        }
        clones_payload = {
            "clones": [
                {"timestamp": "2026-11-29T00:00:00Z", "count": 20, "uniques": 14},
                {"timestamp": "2026-11-30T00:00:00Z", "count": 8, "uniques": 6},
            ]
        }
        views_payload = {
            "views": [
                {"timestamp": "2026-11-29T00:00:00Z", "count": 90, "uniques": 50},
                {"timestamp": "2026-12-01T00:00:00Z", "count": 12, "uniques": 9},
            ]
        }

        merged = at.merge_bucket_series(existing, clones_payload, views_payload)

        self.assertEqual(
            list(merged.keys()),
            ["2026-11-01", "2026-11-29", "2026-11-30", "2026-12-01"],
        )
        # Historical day outside 14-day window preserved
        self.assertEqual(merged["2026-11-01"]["clones"], 15)
        self.assertEqual(merged["2026-11-01"]["views"], 120)
        # Overlapping partial day updated
        self.assertEqual(merged["2026-11-29"]["clones"], 20)
        self.assertEqual(merged["2026-11-29"]["views"], 90)
        # Unmatched dates default missing side to 0
        self.assertEqual(merged["2026-11-30"]["views"], 0)
        self.assertEqual(merged["2026-12-01"]["clones"], 0)

    def test_monthly_and_all_time_rollups(self) -> None:
        daily = {
            "2026-11-23": {"clones": 124, "unique_cloners": 35, "views": 400, "unique_visitors": 200},
            "2026-11-24": {"clones": 88, "unique_cloners": 27, "views": 300, "unique_visitors": 150},
            "2026-12-01": {"clones": 10, "unique_cloners": 7, "views": 50, "unique_visitors": 30},
        }
        weekly = {
            "2026-11-23": {"clones": 212, "unique_cloners": 55, "views": 700, "unique_visitors": 320},
        }

        monthly = at.compute_monthly_summary(daily)
        all_time = at.compute_all_time_summary(daily, weekly, monthly)

        self.assertEqual(monthly["2026-11"]["clones"], 212)
        self.assertEqual(monthly["2026-11"]["views"], 700)
        self.assertEqual(monthly["2026-11"]["days_recorded"], 2)
        self.assertEqual(monthly["2026-11"]["peak_clones_date"], "2026-11-23")
        self.assertEqual(monthly["2026-12"]["clones"], 10)

        self.assertEqual(all_time["total_clones"], 222)
        self.assertEqual(all_time["total_views"], 750)
        self.assertEqual(all_time["first_date"], "2026-11-23")
        self.assertEqual(all_time["last_date"], "2026-12-01")
        self.assertEqual(all_time["months_recorded"], 2)
        self.assertEqual(all_time["weeks_recorded"], 1)

    def test_archive_end_to_end_multi_run_and_empty_case(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "archive"

            run1_payloads = {
                "clones_daily": {
                    "clones": [
                        {"timestamp": "2026-11-16T00:00:00Z", "count": 9, "uniques": 7},
                        {"timestamp": "2026-11-23T00:00:00Z", "count": 124, "uniques": 35},
                    ]
                },
                "clones_weekly": {
                    "clones": [
                        {"timestamp": "2026-11-16T00:00:00Z", "count": 94, "uniques": 40},
                    ]
                },
                "views_daily": {
                    "views": [
                        {"timestamp": "2026-11-16T00:00:00Z", "count": 50, "uniques": 30},
                        {"timestamp": "2026-11-23T00:00:00Z", "count": 610, "uniques": 280},
                    ]
                },
                "views_weekly": {
                    "views": [
                        {"timestamp": "2026-11-16T00:00:00Z", "count": 400, "uniques": 200},
                    ]
                },
                "referrers": [
                    {"referrer": "reddit.com | r/linux", "count": 150, "uniques": 95},
                ],
                "paths": [
                    {
                        "path": "/Lalitmukesh69/smartconnect-linux-but-better",
                        "title": "Smart Connect\nLinux",
                        "count": 500,
                        "uniques": 260,
                    },
                ],
            }

            at.archive_traffic(
                repo="Lalitmukesh69/smartconnect-linux-but-better",
                output_dir=out_dir,
                payloads=run1_payloads,
                snapshot_date="2026-11-30",
            )

            # Second run 20 days later where 11-16 has rolled out of GitHub's 14-day window
            run2_payloads = {
                "clones_daily": {
                    "clones": [
                        {"timestamp": "2026-12-20T00:00:00Z", "count": 18, "uniques": 12},
                    ]
                },
                "clones_weekly": {
                    "clones": [
                        {"timestamp": "2026-12-14T00:00:00Z", "count": 42, "uniques": 25},
                    ]
                },
                "views_daily": {
                    "views": [
                        {"timestamp": "2026-12-20T00:00:00Z", "count": 140, "uniques": 80},
                    ]
                },
                "views_weekly": {
                    "views": [
                        {"timestamp": "2026-12-14T00:00:00Z", "count": 320, "uniques": 170},
                    ]
                },
                "referrers": [
                    {"referrer": "Google", "count": 45, "uniques": 30},
                ],
                "paths": [],
            }

            report = at.archive_traffic(
                repo="Lalitmukesh69/smartconnect-linux-but-better",
                output_dir=out_dir,
                payloads=run2_payloads,
                snapshot_date="2026-12-20",
            )

            daily_json = json.loads((out_dir / "data/daily_traffic.json").read_text())
            self.assertIn("2026-11-16", daily_json)
            self.assertIn("2026-12-20", daily_json)

            monthly_json = json.loads((out_dir / "data/monthly_summary.json").read_text())
            self.assertEqual(monthly_json["2026-11"]["clones"], 133)
            self.assertEqual(monthly_json["2026-12"]["clones"], 18)

            metadata = json.loads((out_dir / "data/metadata.json").read_text())
            self.assertEqual(metadata["all_time"]["total_clones"], 151)
            self.assertEqual(metadata["all_time"]["total_views"], 800)

            with (out_dir / "csv/monthly_traffic.csv").open(newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual([r["month"] for r in rows], ["2026-11", "2026-12"])

            self.assertIn("| `2026-11` | 133 |", report)
            self.assertIn("| `2026-12` | 18 |", report)
            self.assertIn("Google", report)

            # Empty repo snapshot check
            empty_dir = Path(tmp) / "empty"
            empty_report = at.archive_traffic(
                repo="owner/empty",
                output_dir=empty_dir,
                payloads={
                    "clones_daily": {"clones": []},
                    "clones_weekly": {"clones": []},
                    "views_daily": {"views": []},
                    "views_weekly": {"views": []},
                    "referrers": [],
                    "paths": [],
                },
                snapshot_date="2026-11-30",
            )
            self.assertIn("_No monthly data recorded yet._", empty_report)

    def test_sanitizes_markdown_pipes_and_newlines(self) -> None:
        self.assertEqual(at._sanitize_md_cell("a | b\nc"), "a \\| b c")

    def test_cli_with_input_dir_and_step_summary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            in_dir = tmp_path / "inputs"
            out_dir = tmp_path / "out"
            summary_file = tmp_path / "summary.md"
            in_dir.mkdir()

            fixtures = {
                "clones_daily.json": {"clones": [{"timestamp": "2026-11-29T00:00:00Z", "count": 20, "uniques": 14}]},
                "clones_weekly.json": {"clones": [{"timestamp": "2026-11-23T00:00:00Z", "count": 269, "uniques": 90}]},
                "views_daily.json": {"views": [{"timestamp": "2026-11-29T00:00:00Z", "count": 100, "uniques": 60}]},
                "views_weekly.json": {"views": [{"timestamp": "2026-11-23T00:00:00Z", "count": 900, "uniques": 400}]},
                "referrers.json": [{"referrer": "github.com", "count": 40, "uniques": 25}],
                "paths.json": [{"path": "/owner/repo", "title": "Repo", "count": 100, "uniques": 60}],
            }
            for filename, payload in fixtures.items():
                (in_dir / filename).write_text(json.dumps(payload), encoding="utf-8")

            prev_summary = os.environ.get("GITHUB_STEP_SUMMARY")
            os.environ["GITHUB_STEP_SUMMARY"] = str(summary_file)
            try:
                rc = at.main(
                    [
                        "--repo",
                        "Lalitmukesh69/smartconnect-linux-but-better",
                        "--output-dir",
                        str(out_dir),
                        "--snapshot-date",
                        "2026-11-30",
                        "--input-dir",
                        str(in_dir),
                        "--write-step-summary",
                    ]
                )
            finally:
                if prev_summary is None:
                    os.environ.pop("GITHUB_STEP_SUMMARY", None)
                else:
                    os.environ["GITHUB_STEP_SUMMARY"] = prev_summary

            self.assertEqual(rc, 0)
            self.assertTrue((out_dir / "README.md").exists())
            self.assertIn("Total clones", summary_file.read_text(encoding="utf-8"))

    def test_http_client_fetch_and_403_handling(self) -> None:
        requests_seen: list[tuple[str, str]] = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                requests_seen.append((self.path, self.headers.get("Authorization", "")))
                if "forbidden" in self.path:
                    self.send_response(403)
                    self.end_headers()
                    self.wfile.write(b'{"message":"Must have push access to repository"}')
                    return
                body_map = {
                    "/repos/owner/repo/traffic/clones?per=day": {"clones": []},
                    "/repos/owner/repo/traffic/clones?per=week": {"clones": []},
                    "/repos/owner/repo/traffic/views?per=day": {"views": []},
                    "/repos/owner/repo/traffic/views?per=week": {"views": []},
                    "/repos/owner/repo/traffic/popular/referrers": [],
                    "/repos/owner/repo/traffic/popular/paths": [],
                }
                payload = body_map.get(self.path)
                if payload is None:
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(payload).encode("utf-8"))

            def log_message(self, format: str, *args: object) -> None:
                return

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            client = at.GitHubTrafficClient("owner/repo", "secret-token", api_base=base)
            result = client.fetch_all()
            self.assertEqual(set(result.keys()), {
                "clones_daily",
                "clones_weekly",
                "views_daily",
                "views_weekly",
                "referrers",
                "paths",
            })
            self.assertEqual(len(requests_seen), 6)
            self.assertTrue(all(auth == "Bearer secret-token" for _, auth in requests_seen))

            bad_client = at.GitHubTrafficClient("owner/forbidden", "secret-token", api_base=base)
            with self.assertRaises(at.TrafficFetchError) as ctx:
                bad_client.fetch_json("clones?per=day")
            self.assertIn("Administration: Read-only", str(ctx.exception))
        finally:
            server.shutdown()
            server.server_close()

    def test_missing_token_raises_helpful_error(self) -> None:
        with self.assertRaises(at.TrafficFetchError) as ctx:
            at.GitHubTrafficClient("owner/repo", "")
        self.assertIn("TRAFFIC_PAT", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
