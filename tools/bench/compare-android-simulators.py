#!/usr/bin/env python3
"""Measure one runtime on Linux. Run each arm in its own guarded systemd scope."""

import argparse
import json
import os
import re
import subprocess
import tempfile
import time
from collections import Counter
from pathlib import Path
from uuid import uuid4


def instrumentation(log):
    fields = {}
    cases = {}
    expected = None
    runner_errors = 0
    statuses = {0: "passed", -1: "error", -2: "failed", -3: "ignored", -4: "assumption_failed"}
    for line in log.splitlines():
        if line.startswith("INSTRUMENTATION_STATUS: "):
            key, _, value = line.split(": ", 1)[1].partition("=")
            fields[key] = value
        elif line.startswith("INSTRUMENTATION_STATUS_CODE: "):
            code = int(line.rsplit(" ", 1)[1])
            if "numtests" in fields:
                expected = int(fields["numtests"])
            if fields.get("class") == "Test mechanism":
                runner_errors += code in {-1, -2}
            elif "class" in fields and "test" in fields:
                name = f'{fields["class"]}#{fields["test"]}'
                status = statuses.get(code)
                if status:
                    cases[name] = status
                elif code == 1:
                    cases.setdefault(name, "running")
            fields.clear()
    return {
        "expected": expected,
        "finished": bool(re.search(r"^INSTRUMENTATION_CODE: -1\s*$", log, re.M)),
        "runner_errors": runner_errors,
        "counts": dict(Counter(cases.values())),
        "tests": cases,
    }


def run_tests(args, env, prefix, directory):
    android = [args.binary, "--no-metrics", "apksim", "--"]
    commands = []
    for index in range(args.parallel):
        runner_args = ["-e", "class", args.classes] if args.classes else []
        if args.parallel > 1:
            runner_args += ["-e", "numShards", str(args.parallel), "-e", "shardIndex", str(index)]
        instance = f"{prefix}{index}"
        if args.runtime == "raydo":
            command = [args.binary, "test", "--raw", "--test", args.test_apk,
                       "--timeout", str(args.timeout), "--artifacts", directory / f"artifacts-{index}"]
            if args.apk.resolve() != args.test_apk.resolve():
                command += ["--app", args.apk]
            for apk in args.extra_apk:
                command += ["--extra-apk", apk]
        elif args.runtime == "apksim":
            command = [args.binary, "--no-defaults", "--headless", "--data-slots", instance,
                       "--timeout", str(args.timeout), "--instrument", args.test_apk]
        else:
            installs = dict.fromkeys(apk.resolve() for apk in [args.apk, args.test_apk, *args.extra_apk])
            for install_index, apk in enumerate(installs):
                with (directory / f"install-{index}-{install_index}.log").open("w") as log:
                    subprocess.run([*android, "install", "--instance", instance, apk], env=env,
                                   stdout=log, stderr=subprocess.STDOUT, timeout=args.timeout,
                                   check=True)
            command = [*android, "am", "--instance", instance, "instrument", "-w", "-r",
                       "--timeout", str(args.timeout)]
        command += runner_args
        if args.runtime == "apksim":
            command.append(args.apk)
        elif args.runtime == "droidsim":
            command.append(args.runner)
        commands.append(command)

    processes = []
    start = time.monotonic()
    try:
        for index, command in enumerate(commands):
            with (directory / f"shard-{index}.log").open("w") as log:
                processes.append(subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                                                 stdout=log, stderr=subprocess.STDOUT))
        deadline = start + args.timeout + 5
        for process in processes:
            try:
                process.wait(timeout=max(0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        elapsed = round(time.monotonic() - start, 3)
    finally:
        for process in processes:
            if process.poll() is None:
                process.terminate()
                process.wait()

    shards = []
    for index, process in enumerate(processes):
        result = instrumentation((directory / f"shard-{index}.log").read_text(errors="replace"))
        shards.append(dict(result, exit_code=process.returncode))
    tests = Counter(name for shard in shards for name in shard["tests"])
    complete = bool(tests) and all(
        shard["finished"] and not shard["runner_errors"] and not shard["counts"].get("running")
        and len(shard["tests"]) == shard["expected"] for shard in shards
    ) and all(count == 1 for count in tests.values())
    return {"seconds": elapsed, "complete": complete, "shards": shards}


def process_scope(pid):
    membership = Path(f"/proc/{pid}/cgroup").read_text()
    cgroup = next(line[3:] for line in membership.splitlines() if line.startswith("0::"))
    return Path("/sys/fs/cgroup") / cgroup.lstrip("/")


def scope_memory(scopes, exclude):
    pss = 0
    anon_shmem = 0
    pids = set()
    for scope in scopes:
        pids.update((scope / "cgroup.procs").read_text().split())
        if not scopes.intersection(scope.parents):
            stats = dict(line.split() for line in (scope / "memory.stat").read_text().splitlines())
            anon_shmem += int(stats["anon"]) + int(stats["shmem"])
    unreadable = 0
    for pid in pids - exclude:
        try:
            smaps = Path(f"/proc/{pid}/smaps_rollup").read_text()
            pss += int(next(line.split()[1] for line in smaps.splitlines() if line.startswith("Pss:")))
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            unreadable += 1
    return {
        "pss_mib": None if unreadable else round(pss / 1024, 2),
        "anon_shmem_mib": round(anon_shmem / 1024**2, 2),
        "processes": len(pids - exclude),
        "unreadable_pss_processes": unreadable,
        "scopes": len(scopes),
    }


def run_launches(args, env, prefix, directory):
    scope = process_scope("self")
    if (scope / "memory.max").read_text().strip() == "max":
        raise RuntimeError("Run launch measurements in a dedicated systemd scope with a memory limit.")
    exclude = set((scope / "cgroup.procs").read_text().split())
    baseline = scope_memory({scope}, exclude)
    android = [args.binary, "--no-metrics", "apksim", "--"]
    processes = []
    instances = []

    def launch(index, label):
        instance = f"{prefix}{index}"
        log_path = directory / f"launch-{label}-{index}.log"
        start = time.monotonic()
        if args.runtime == "raydo":
            instances.append(instance)
            with log_path.with_suffix(".stderr").open("w") as err:
                process = subprocess.run(
                    [args.binary, "launch", "--engine", "art", "--json", "--keep",
                     "--session", instance, "--display", "1080x2400", "--density", "420",
                     "--timeout", str(args.timeout), "--service", "network:off", args.apk],
                    env=env, stdout=subprocess.PIPE, stderr=err, timeout=args.timeout + 5)
            ready_ms = round((time.monotonic() - start) * 1000, 1)
            log_path.write_bytes(process.stdout)
            process.check_returncode()
            result = json.loads(process.stdout)
            if (result["status"] != "pass" or not result["result"]["settle"]["settled"]
                    or result["result"]["first_frame"].get("placeholder")):
                raise RuntimeError(f"Raydo did not confirm a settled frame. See {log_path}")
            return ready_ms
        if args.runtime == "apksim":
            command = [args.binary, "--headless", "--no-defaults", "--data-slots", instance,
                       "--device", "411x914@2.625", args.apk]
            marker = re.compile(r"\[apksim\] first-frame\s+\d+ ms")
        else:
            command = [*android, args.apk, "--headless", "--renderer", "software", "--instance", instance]
            marker = re.compile(r"droidsim-wm: finishDrawing Window\{[^}]+\}.*-> shown")
            instances.append(instance)
        with log_path.open("w") as log, log_path.open() as reader:
            process = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                                       stdout=log, stderr=subprocess.STDOUT)
            processes.append(process)
            while time.monotonic() < start + args.timeout:
                while True:
                    offset = reader.tell()
                    line = reader.readline()
                    if not line.endswith("\n"):
                        reader.seek(offset)
                        break
                    if marker.search(line) and process.poll() is None:
                        return round((time.monotonic() - start) * 1000, 1)
                if process.poll() is not None:
                    break
                time.sleep(0.005)
        raise RuntimeError(f"{args.runtime} did not reach its frame marker. See {log_path}")

    def close():
        for instance in instances:
            command = ([args.binary, "session", "destroy", instance] if args.runtime == "raydo"
                       else [*android, "ctl", instance, "quit"])
            subprocess.run(command, env=env, timeout=15, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, check=args.runtime == "raydo")
        instances.clear()
        for process in processes:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        processes.clear()

    rows = []
    try:
        for index in range(args.parallel):
            launch(index, "warmup")
        close()
        for repeat in range(args.rounds):
            launches = []
            memory = {}
            for index in range(args.parallel):
                launches.append(launch(index, str(repeat)))
                if index in {0, args.parallel - 1}:
                    time.sleep(3)
                    if any(process.poll() is not None for process in processes):
                        raise RuntimeError("A simulator exited before the memory sample.")
                    scopes = {scope}
                    if args.runtime == "raydo":
                        for instance in instances:
                            raw = subprocess.check_output(
                                [args.binary, "session", "status", "--json", instance],
                                env=env, timeout=15)
                            status = json.loads(raw)["result"]
                            if not status["launched"] or not status["guest_pid"]:
                                raise RuntimeError(f"Raydo Session {instance} became inactive.")
                            scopes.add(process_scope(status["guest_pid"]))
                    memory[index + 1] = scope_memory(scopes, exclude)
            rows.append({"ready_ms": launches, "memory": memory})
            close()
    finally:
        close()
    return {"baseline": baseline, "runs": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["launch", "test"])
    parser.add_argument("runtime", choices=["raydo", "apksim", "droidsim"])
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--apk", type=Path, required=True)
    parser.add_argument("--test-apk", type=Path)
    parser.add_argument("--extra-apk", action="append", type=Path, default=[],
                        help="Companion APK to install for Raydo and droidsim tests")
    parser.add_argument("--runner", help="Droidsim instrumentation package/runner")
    parser.add_argument("--classes", help="Comma-separated AndroidJUnitRunner class selection")
    parser.add_argument("--out", type=Path, required=True, help="New directory for raw results")
    parser.add_argument("--parallel", type=int, default=1, help="Concurrent instances or test shards")
    parser.add_argument("--rounds", type=int, default=3, help="Measured launch cohorts")
    parser.add_argument("--timeout", type=int, default=45, help="Timeout per launch or suite")
    args = parser.parse_args()
    if min(args.parallel, args.rounds, args.timeout) < 1:
        parser.error("--parallel, --rounds and --timeout must be positive")
    if args.mode == "test" and (not args.test_apk or args.runtime == "droidsim" and not args.runner):
        parser.error("test mode needs --test-apk and the droidsim arm also needs --runner")
    args.out.mkdir(parents=True)
    prefix = f"rb{uuid4().hex[:8]}x"
    env = dict(os.environ, ANDROID_CLI_APKSIM="1", APKSIM_STANDBY="0", APKSIM_NO_CORE="1")
    with tempfile.TemporaryDirectory(prefix="raydo-bench-") as temporary:
        env["RAYDO_RUNTIME_DIR"] = temporary
        runner = run_launches if args.mode == "launch" else run_tests
        result = runner(args, env, prefix, args.out)
    result.update(mode=args.mode, runtime=args.runtime, apk=args.apk.name, parallel=args.parallel)
    output = json.dumps(result, indent=2) + "\n"
    (args.out / "result.json").write_text(output)
    print(output, end="")
    if args.runtime == "droidsim":
        with (args.out / "reset.log").open("w") as log:
            subprocess.run([args.binary, "--no-metrics", "apksim", "--", "reset",
                            *(f"{prefix}{index}" for index in range(args.parallel))],
                           env=env, stdout=log, stderr=subprocess.STDOUT, timeout=20, check=True)


if __name__ == "__main__":
    main()
