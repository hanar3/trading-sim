#!/usr/bin/env python3
"""Export the arena/lazy Criterion comparison (timing CIs, not latency quantiles)."""
import argparse
import csv
import json
from pathlib import Path
import sys

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--baseline', default='arena-current')
args = parser.parse_args()
root = Path(__file__).resolve().parents[1] / 'target' / 'criterion'
files = sorted(root.glob(f'arena_compare_*/**/{args.baseline}/estimates.json'))
if not files:
    raise SystemExit('No comparison results; run the arena_comparison benchmark first.')
writer = csv.writer(sys.stdout)
writer.writerow(['scenario', 'implementation', 'count', 'estimator', 'estimate_ns', 'ci95_lower_ns', 'ci95_upper_ns'])
for path in files:
    parts = path.relative_to(root).parts
    data = json.loads(path.read_text())
    kind = 'slope' if data.get('slope') is not None else 'mean'
    estimate = data[kind]
    interval = estimate['confidence_interval']
    writer.writerow([parts[0].removeprefix('arena_compare_'), parts[1], parts[2] if len(parts) == 5 else '',
                     kind, estimate['point_estimate'], interval['lower_bound'], interval['upper_bound']])
