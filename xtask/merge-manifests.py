#!/usr/bin/env python3
"""Join each image's per-architecture digests into one manifest list.

Reads the bake metadata files the release's `images` jobs wrote (one per
architecture), tags a manifest list over both digests as `$VERSION` and
`latest`, and prints `images=<JSON>` for GitHub Actions: one
`{"name": repository, "digest": list digest}` per image, the subjects the
provenance attestations are made for.
"""

import json
import os
import subprocess
import sys


def run(*args: str) -> str:
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def main(paths: list[str]) -> int:
    builds = [json.load(open(path)) for path in paths]
    images = []
    for target, first in sorted(builds[0].items()):
        repository = first["image.name"].split(",")[0]
        names = [f"{repository}:{os.environ['VERSION']}", f"{repository}:latest"]
        digests = [build[target]["containerimage.digest"] for build in builds]
        tags = [arg for name in names for arg in ("-t", name)]
        run("docker", "buildx", "imagetools", "create", *tags, *(f"{repository}@{d}" for d in digests))
        manifest = json.loads(run("docker", "buildx", "imagetools", "inspect", names[0], "--format", "{{json .Manifest}}"))
        images.append({"name": repository, "digest": manifest["digest"]})
        print(f"{repository}: {len(digests)} platforms", file=sys.stderr)
    print("images=" + json.dumps(images, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
