"""Compare parsers in separate processes with identical FFprobe-shaped input."""

import hashlib
import json
import platform
import resource
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def run(engine, path):
    from reelvault.media.timing import parse_timing

    raw = path.read_bytes()
    if engine == "rust":
        from reelvault_native import parse_timing as native
    times = []
    for _ in range(5):
        start = time.perf_counter()
        if engine == "rust":
            frames, keys = native(raw)
        else:
            result = parse_timing(json.loads(raw))
            frames, keys = result["frames"], result["keyframes"]
            del result
        times.append(time.perf_counter() - start)
        peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        digest = hashlib.sha256(json.dumps([frames, keys]).encode()).hexdigest()
        del frames, keys
    return dict(
        engine=engine,
        median_s=statistics.median(times),
        times=times,
        peak_bytes=peak * (1 if sys.platform == "darwin" else 1024),
        digest=digest,
    )


def compare():
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "frames.json"
        with path.open("w") as stream:
            stream.write('{"format":{"start_time":"0.000000"},"frames":[')
            for i in range(432000):
                if i:
                    stream.write(",")
                stream.write(
                    f'{{"key_frame":{int(i % 120 == 0)},'
                    f'"best_effort_timestamp_time":"{i / 60:.6f}"}}'
                )
            stream.write("]}")
        results = [
            json.loads(
                subprocess.check_output(
                    [sys.executable, "-m", "benchmarks.native_timing", engine, str(path)]
                )
            )
            for engine in ("python", "rust")
        ]
        assert results[0]["digest"] == results[1]["digest"]
        return dict(
            platform=platform.platform(),
            python=platform.python_version(),
            frames=432000,
            runs=results,
        )


if __name__ == "__main__":
    print(
        json.dumps(
            run(sys.argv[1], Path(sys.argv[2])) if len(sys.argv) > 1 else compare(), indent=2
        )
    )
