"""Compare initial torrent probes with a bounded, loopback-only source-lab run."""

import argparse
import csv
import hashlib
import json
import runpy
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


startup_benchmark = runpy.run_path(str(Path(__file__).with_name("benchmark-startup.py")))
fixture = startup_benchmark["fixture"]
run_test_process = startup_benchmark["run_test_process"]
GOOD = (0, 0)
SCENARIOS = {
    "first": [GOOD],
    "second": [None, GOOD],
    "fourth": [None] * 3 + [GOOD],
    "fifth": [None] * 4 + [GOOD],
    "eighth": [None] * 7 + [GOOD],
    "slow-first": [(0, 2.8)],
    "fast-backup": [(0, 2.8), GOOD],
    "no-source": [None] * 8,
}
RADICAL_SCENARIOS = {
    "tenth": [None] * 9 + [GOOD],
    "ten-live": [GOOD] * 10,
    "ten-live-512kib": [GOOD] * 10,
    "ten-live-96kib": [GOOD] * 10,
    "backup-vanishes": [None, (0, 0, 0.6), None, GOOD],
    "primary-catching-up": [(0, 0.9), GOOD],
    "late-seventh-512kib": [None] * 6 + [GOOD, GOOD, GOOD, GOOD],
    "late-ninth-96kib": [None] * 8 + [GOOD, GOOD],
    "uneven-512kib": [(0.8, 0.2), (1.1, 0.1), (0.25, 0.4), None, (1.5, 0.2),
                      GOOD, (0.5, 0.1), None, GOOD, (0.2, 0.7)],
    "uneven-96kib": [(0.6, 0.5), (1.2, 0.4), (0.25, 0.4), None, (1.1, 0.2),
                     GOOD, (0.5, 0.1), None, GOOD, (0.2, 0.7)],
    "thirteen-live-512kib": [GOOD] * 13,
    "thirteen-live-96kib": [GOOD] * 13,
    "thirteenth": [None] * 12 + [GOOD],
    "thirteenth-96kib": [None] * 12 + [GOOD],
    "twenty-first": [None] * 20 + [GOOD],
    "backup-delayed-metadata": [None, (1.7, 0.15)],
    "backup-delayed-ranges": [None, (0.25, 1.65)],
    "backup-behind-busy-read-slots": [None, (0, 8), (0, 8), (0, 8), GOOD],
}
SHARED_BANDWIDTH = {
    name: 1024 * rate for name in RADICAL_SCENARIOS for rate in (96, 512)
    if name.endswith(f"-{rate}kib")
}
VARIANTS = {
    "current-1+3": [],
    "3+0-4s": ["--first-source-probes", "3,0,4000"],
    "4+0-4s": ["--first-source-probes", "4,0,4000"],
    "3+5-2s": ["--first-source-probes", "3,5,2000"],
    "3+5-4s": ["--first-source-probes", "3,5,4000"],
    "10+0-4s": ["--first-source-probes", "10,0,4000"],
}
ADAPTIVE_VARIANTS = {
    f"adaptive-{schedule}": ["--adaptive-probes", schedule]
    for schedule in ("current", "fixed", "jump", "fast", "six", "metadata", "wide", "gradual",
                     "3-to-6", "6-to-9", "9-to-12")
}


def run_scenario(args, index, name, signals):
    signals = signals + [None] * (args.candidates - len(signals))
    sessions = []
    metrics = {}
    with fixture(signals, bytes_per_second=SHARED_BANDWIDTH.get(name), metrics=metrics) as (streams, reset):
        order = {stream["infoHash"]: rank for rank, stream in enumerate(streams, 1)}
        for stream in streams:
            stream["name"] = "720p WEB-DL"
        spec = args.output / f"{name}.json"
        spec.write_text(json.dumps({"cases": [{"id": "tt0000001", "name": name,
                                               "kind": "movie", "quality": "720p", "streams": streams}]}),
                        encoding="utf-8")
        for repetition in range(1, args.repetitions + 1):
            variants = [(label, flags) for label, flags in {**VARIANTS, **ADAPTIVE_VARIANTS}.items()
                        if label in args.variant]
            offset = (index + (repetition - 1) // 2) % len(variants)
            variants = variants[offset:] + variants[:offset]
            if repetition % 2 == 0:
                variants.reverse()
            for position, (label, flags) in enumerate(variants, 1):
                result = args.output / f"{name}-{repetition}-{label}.csv"
                reset()
                command = [
                    str(args.exe), "--suite", str(spec), "--csv", str(result),
                    "--stream-preview-results", "--refill-preview-slots", "--defer-preview-refill",
                    "--metadata-switch-ms", "15000", "--handoff-timeout-ms", "4000",
                    "--handoff-candidates", "2", "--refresh-expired-previews",
                    "--handoff-delay-ms", str(args.handoff_delay_ms),
                    "--max-attempts", str(1 if name == "no-source" else args.max_attempts), *flags,
                ]
                stdout, status, exit_code = "", "", ""
                try:
                    completed = run_test_process(command, timeout=125, extra_env={"TOKIO_WORKER_THREADS": "2"})
                    stdout, exit_code = completed.stdout, completed.returncode
                    if exit_code:
                        status = "blad_procesu"
                except subprocess.TimeoutExpired:
                    status = "timeout_testera"
                except OSError:
                    status = "blad_uruchomienia_testera"
                attempts = []
                if result.is_file():
                    with result.open(encoding="utf-8-sig", errors="replace", newline="") as file:
                        for row in csv.DictReader(file, delimiter=";"):
                            if None in row or None in row.values() or not row.get("wynik"):
                                status = status or "niepelny_raport"
                                break
                            attempts.append(row)
                first = attempts[0] if attempts else {}
                last = attempts[-1] if attempts else {}
                if last.get("wynik") == "storage_full":
                    status = "storage_full"
                final = next((row for row in attempts if row["wynik"] == "probki_dostepne"), {})
                winner = final.get("zrodlo_wygrywajace", "").split(":", 1)[0]
                initial = first.get("id_torrenta", "")
                trace = next((line.split()[1:] for line in stdout.splitlines()
                              if line.startswith("first_source_probe ")), None)
                adaptive = next((line.split()[1:] for line in stdout.splitlines()
                                 if line.startswith("adaptive_probes ")), None)
                if not status and attempts and (
                    (trace is not None) != ("--first-source-probes" in flags)
                    or (adaptive is not None) != ("--adaptive-probes" in flags)
                    or (trace is None and order.get(initial) != 1)
                    or (final and winner not in order)
                ):
                    status = "niezgodny_slad_testera"
                handoffs = []
                for row in attempts:
                    try:
                        handoffs.extend(json.loads(row.get("potwierdzenia_json") or "[]"))
                    except json.JSONDecodeError:
                        status = status or "niepelny_raport"
                        break
                verified_handoff = next((entry for entry in reversed(handoffs)
                                         if entry["wynik"] == "dane_potwierdzone"), None)
                sessions.append({
                    "scenariusz": name, "powtorzenie": repetition, "wariant": label,
                    "kolejnosc": position, "stan_startu": "zimny_tester",
                    "limit_transferu_B_s": SHARED_BANDWIDTH.get(name, ""),
                    "wynik": status or last.get("wynik", "brak_raportu"), "kod_procesu": exit_code,
                    "pierwsze_zrodlo": order.get(initial, ""), "zwyciezca": order.get(winner, ""),
                    "start_z_pierwszego": int(bool(winner) and winner == initial), "sukces": int(bool(final)),
                    "start_z_pierwszego_w_rankingu": int(order.get(winner) == 1),
                    "czas_do_probek_ms": final.get("decyzja_od_poczatku_ms", ""),
                    "koniec_ms": last.get("decyzja_od_poczatku_ms", ""), "proby": len(attempts),
                    "sondy_przed_startem": trace[1] if trace else 0,
                    "potwierdzenie_przed_startem": trace[2] if trace else 0,
                    "czas_sond_przed_startem_ms": trace[3] if trace else 0,
                    "bajty_wideo_wyslane_przez_peera": metrics["payload_bytes"],
                    "dodatkowy_koszt_przelaczenia_ms": args.handoff_delay_ms,
                    "uruchomione_sondy_adaptacyjne": adaptive[0] if adaptive else 0,
                    "szczyt_sond_adaptacyjnych": adaptive[1] if adaptive else 0,
                    "liczba_potwierdzen": len(handoffs),
                    "czas_potwierdzonego_przelaczenia_ms": (
                        verified_handoff["koniec_ms"] - verified_handoff["start_ms"] if verified_handoff else ""),
                    "potwierdzenia_json": json.dumps(handoffs),
                })
                print(name, repetition, label, sessions[-1]["wynik"], flush=True)
    return sessions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repetitions", type=int, default=2)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--candidates", type=int, choices=(8, 10, 13, 21), default=8)
    parser.add_argument("--max-attempts", type=int, default=4)
    parser.add_argument("--handoff-delay-ms", type=int, default=0)
    parser.add_argument("--scenario", choices=[*SCENARIOS, *RADICAL_SCENARIOS], action="append")
    parser.add_argument("--variant", choices=[*VARIANTS, *ADAPTIVE_VARIANTS], action="append")
    args = parser.parse_args()
    if min(args.jobs, args.repetitions, args.max_attempts) < 1:
        parser.error("--jobs, --repetitions and --max-attempts must be positive")
    if args.variant is None:
        args.variant = [label for label in VARIANTS if label != "10+0-4s"]
    elif "adaptive-current" in args.variant:
        args.candidates = 21
    elif "adaptive-9-to-12" in args.variant:
        args.candidates = max(args.candidates, 13)
    elif "10+0-4s" in args.variant or any(label in ADAPTIVE_VARIANTS for label in args.variant):
        args.candidates = max(args.candidates, 10)
    scenarios = {**SCENARIOS, **RADICAL_SCENARIOS} if args.scenario else SCENARIOS
    scenarios = {name: signals for name, signals in scenarios.items()
                 if not args.scenario or name in args.scenario}
    args.exe = args.exe.resolve(strict=True)
    with args.exe.open("rb") as file:
        exe_hash = hashlib.file_digest(file, "sha256").hexdigest()
    args.output.mkdir(parents=True, exist_ok=False)
    (args.output / "plan-A-B.json").write_text(json.dumps({
        "exe_sha256": exe_hash, "scenariusze": list(scenarios), "warianty": args.variant,
        "powtorzenia": args.repetitions, "rownolegle_scenariusze": args.jobs,
        "limit_prob": args.max_attempts, "kandydaci": args.candidates, "limit_procesu_s": 125,
        "dodatkowy_koszt_przelaczenia_ms": args.handoff_delay_ms,
        "sesje_zaplanowane": len(scenarios) * len(set(args.variant)) * args.repetitions,
    }, indent=2), encoding="utf-8")
    with ThreadPoolExecutor(max_workers=args.jobs) as executor, \
            (args.output / "sesje.csv").open("w", encoding="utf-8-sig", newline="") as file:
        runs = [executor.submit(run_scenario, args, index, name, signals)
                for index, (name, signals) in enumerate(scenarios.items())]
        writer = None
        for result in runs:
            rows = result.result()
            if writer is None:
                writer = csv.DictWriter(file, fieldnames=list(rows[0]), delimiter=";")
                writer.writeheader()
            writer.writerows(rows)
            file.flush()


if __name__ == "__main__":
    main()
