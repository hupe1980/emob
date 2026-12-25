"""Time the station search/detail/return journey against a loopback cargo xtask demo."""

import argparse
import base64
import json
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from math import ceil
from pathlib import Path
from time import perf_counter
from urllib.parse import urlsplit


def measure(estate, headers):
    def ask(path):
        connection = HTTPConnection("127.0.0.1", estate.port, timeout=10)
        try:
            connection.request("GET", path, headers=headers)
            response = connection.getresponse()
            body = response.read()
            if response.status != 200:
                raise ValueError(f"demo returned HTTP {response.status}")
        finally:
            connection.close()
        return json.loads(body)

    def search():
        found = ask("/api/stations?q=CP-3")
        return [station["identity"] for station in found["items"]]

    started = perf_counter()
    if search() != ["CP-3"]:
        raise ValueError("the search did not find the station alone")
    ask("/api/stations/CP-3")
    if search() != ["CP-3"]:
        raise ValueError("the returned list lost the station")
    return (perf_counter() - started) * 1000


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("links", type=Path, help="file written by cargo xtask demo --links")
    args = parser.parse_args()
    values = dict(line.split("=", 1) for line in args.links.read_text().splitlines())
    estate = urlsplit(values["heute"])
    if estate.scheme != "http" or estate.hostname != "127.0.0.1" or not estate.port:
        parser.error("expected the local demo desk")
    token = base64.b64encode(f"demo:{values['token']}".encode()).decode()
    headers = {"Authorization": f"Basic {token}"}
    measure(estate, headers)
    for workers in (1, 16):
        with ThreadPoolExecutor(workers) as pool:
            futures = [pool.submit(measure, estate, headers) for _ in range(100)]
            times = sorted(future.result() for future in futures)
        p95 = times[ceil(0.95 * len(times)) - 1]
        print(f"{workers:2} workers · {len(times)} correct journeys · "
              f"p50 {times[49]:.1f} ms · p95 {p95:.1f} ms")


if __name__ == "__main__":
    main()
