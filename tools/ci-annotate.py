#!/usr/bin/env python3
"""A browser run's failure, from its log, as GitHub annotations: what read without signing in to see the logs.

Usage: ci-annotate.py LOG

Two annotations: the failure itself (the step, its error, the console and what the server said), and what the page
showed as it failed (`the page said:`, which the test prints, up to its picture). Each is one line of at most 1,800
characters, its lines joined with " | ". With no failure line in the log, its last lines stand for it.
"""

import sys

AT_MOST = 1800


def annotation(title, lines):
    text = " | ".join(line.strip() for line in lines if line.strip())[:AT_MOST]
    # (A workflow command's message: a percent sign, a carriage return and a line feed written as their codes.)
    text = text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
    print(f"::error title={title}::{text}")


def main(path):
    lines = open(path, encoding="utf-8", errors="replace").read().splitlines()
    failed = next((i for i, line in enumerate(lines) if "FAIL " in line or line.startswith("Slower")), None)
    start = max(0, len(lines) - 25) if failed is None else failed
    said = next((i for i in range(start, len(lines)) if "the page said:" in lines[i]), None)
    end = said if said is not None else min(len(lines), start + 25)
    annotation("The failure", lines[max(0, start - 2) : end])
    if said is not None:
        shown = next((i for i in range(said, len(lines)) if lines[i].strip().startswith("its picture")), min(len(lines), said + 32))
        annotation("What the page said", lines[said:shown])


if __name__ == "__main__":
    main(sys.argv[1])
