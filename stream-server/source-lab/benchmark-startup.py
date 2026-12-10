"""Compare source-lab startup policies on local fixtures or a frozen catalog."""

import argparse
import csv
import hashlib
import json
import os
import socket
import struct
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import chain, count
from pathlib import Path
from socketserver import BaseRequestHandler, ThreadingTCPServer


def bencode(value):
    if isinstance(value, int):
        return b"i%de" % value
    if isinstance(value, bytes):
        return b"%d:" % len(value) + value
    return b"d" + b"".join(bencode(k) + bencode(v) for k, v in sorted(value.items())) + b"e"


@contextmanager
def running(server):
    with server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def fixture(signals, bytes_per_second=None, metrics=None):
    chunks = [bytes([i]) * 16384 for i in range(1, 5)]
    torrents = {}
    hashes = []
    started_at = time.monotonic()
    next_payload_at = started_at
    payload_lock = threading.Lock()

    def reset():
        nonlocal started_at, next_payload_at
        with payload_lock:
            started_at = next_payload_at = time.monotonic()
            if metrics is not None:
                metrics["payload_bytes"] = 0

    def pace_payload(size, generation):
        nonlocal next_payload_at
        if bytes_per_second is None:
            return
        with payload_lock:
            if generation != started_at:
                return
            now = time.monotonic()
            next_payload_at = max(now, next_payload_at) + size / bytes_per_second
            delay = next_payload_at - now
        time.sleep(delay)

    for index, signal in enumerate(signals):
        info = bencode({
            b"length": sum(map(len, chunks)),
            b"name": f"fixture-{index}.mkv".encode(),
            b"piece length": len(chunks[0]),
            b"pieces": b"".join(hashlib.sha1(piece).digest() for piece in chunks),
        })
        digest = hashlib.sha1(info).digest()
        hashes.append(digest.hex())
        if signal is not None:
            metadata_delay, range_delay = signal[:2]
            unavailable_from = signal[2] if len(signal) >= 3 else None
            available_again = signal[3] if len(signal) >= 4 else float("inf")
            ignored_piece = signal[4] if len(signal) >= 5 else None
            torrents[digest] = (info, metadata_delay, range_delay, unavailable_from, available_again, ignored_piece)

    class Peer(BaseRequestHandler):
        def handle(self):
            self.request.settimeout(125)
            try:
                with self.request.makefile("rb") as incoming:
                    intro = bytearray(incoming.read(68))
                    if len(intro) != 68 or bytes(intro[28:48]) not in torrents:
                        return
                    generation = started_at
                    metadata, metadata_delay, range_delay, unavailable_from, available_again, ignored_piece = torrents[bytes(intro[28:48])]
                    if unavailable_from is not None and unavailable_from <= time.monotonic() - started_at < available_again:
                        return
                    intro[20:28] = b"\0" * 5 + b"\x10" + b"\0" * 2
                    intro[48:68] = b"-PJSRCL-123456789012"
                    self.request.sendall(intro)

                    def send(kind, body=b""):
                        self.request.sendall(struct.pack(">IB", len(body) + 1, kind) + body)

                    def delay(seconds):
                        while seconds >= 1:
                            time.sleep(1)
                            self.request.sendall(b"\0" * 4)
                            seconds -= 1
                        time.sleep(seconds)

                    send(20, b"\0" + bencode({b"m": {b"ut_metadata": 1}, b"metadata_size": len(metadata)}))
                    send(5, b"\xf0")
                    send(1)
                    first_range = True
                    while length := incoming.read(4):
                        size, = struct.unpack(">I", length)
                        if not size:
                            continue
                        message = incoming.read(size)
                        if message[:2] == b"\x14\x01":
                            delay(metadata_delay)
                            send(20, b"\x03" + bencode({
                                b"msg_type": 1, b"piece": 0, b"total_size": len(metadata),
                            }) + metadata)
                        elif message[:1] == b"\x06":
                            piece, offset, count = struct.unpack(">III", message[1:13])
                            if piece == ignored_piece:
                                continue
                            if first_range:
                                delay(range_delay)
                                first_range = False
                            pace_payload(count, generation)
                            payload = chunks[piece][offset:offset + count]
                            send(7, message[1:9] + payload)
                            if metrics is not None:
                                with payload_lock:
                                    if generation == started_at:
                                        metrics["payload_bytes"] += len(payload)
            except (OSError, struct.error):
                return

    class Tracker(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            peers = socket.inet_aton("127.0.0.1") + struct.pack(">H", peer_port)
            data = bencode({b"complete": 1, b"incomplete": 0, b"interval": 30, b"peers": peers})
            try:
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            except ConnectionError:
                pass

    peer = ThreadingTCPServer(("127.0.0.1", 0), Peer)
    peer.daemon_threads = True
    with running(peer) as peer_port, running(ThreadingHTTPServer(("127.0.0.1", 0), Tracker)) as port:
        streams = [
            {"infoHash": digest, "fileIdx": 0, "name": "1080p WEB-DL",
             "seeders": seeders, "sources": [f"http://127.0.0.1:{port}/announce"]}
            for digest, seeders in zip(hashes, chain((500, 90, 50, 20, 5), (max(1, 4-i) for i in count())))
        ]
        yield streams, reset


BASELINE = ("bazowy", [])
METADATA = ("metadane-15s", ["--metadata-switch-ms", "15000"])
HANDOFF = ("potwierdzenie-4s", METADATA[1] + ["--handoff-timeout-ms", "4000"])
SECOND_HANDOFF = ("dwa-potwierdzenia", HANDOFF[1] + ["--handoff-candidates", "2"])
HANDOFF_SEQUENCE = [BASELINE, HANDOFF, SECOND_HANDOFF]
HANDOFF_COMPARISON = [BASELINE, METADATA, HANDOFF]
THRESHOLDS = [
    BASELINE,
    ("metadane-10s", ["--metadata-switch-ms", "10000"]),
    METADATA,
    ("metadane-20s", ["--metadata-switch-ms", "20000"]),
]
OBSERVE = ("obserwacja-60s", ["--observe-source-ms", "60000", "--without-previews", "--max-attempts", "1"])
GOOD = (0, 0)
STALLS = [(f"zastoj-{seconds}s", ["--stall-ms", str(seconds * 1000)]) for seconds in (8, 12, 18)]
WIDTHS = [
    (f"sondy-1+{count}", ["--preview-count", str(count)] + (METADATA[1] if count else []))
    for count in range(4)
]
PREVIEW_PROVIDERS = [
    ("sondy-wedlug-rankingu", ["--metadata-switch-ms", "5000", "--max-attempts", "5"]),
    ("sonda-innego-dostawcy", ["--metadata-switch-ms", "5000", "--max-attempts", "5", "--diverse-previews"]),
]
RANKINGS = [(mode, ["--without-previews", "--max-attempts", "3", "--ranking", mode])
            for mode in ("smart", "seeders", "smallest")]
DIVERSE_METADATA = [{"provider": name} for name in ("addon-a", "addon-a", "addon-a", "addon-a", "addon-b")]
RANK_METADATA = [
    {"name": "1080p REMUX BluRay", "sizeBytes": 25_000_000_000},
    {"name": "1080p WEB-DL", "sizeBytes": 3_500_000_000},
    {"name": "1080p WEB-DL", "sizeBytes": 800_000_000},
]
PREVIEW_SCHEDULING = [
    ("partia-1+3", []),
    ("rezerwacja-inny-dostawca", ["--diverse-previews"]),
    ("wczesny-wynik", ["--stream-preview-results"]),
    ("uzupelnienie-slotu", ["--refill-preview-slots"]),
]
CATALOG_VARIANTS = [*HANDOFF_SEQUENCE, *RANKINGS, *THRESHOLDS[1:], OBSERVE, *STALLS, *WIDTHS]


def scheduled_preview_variants(*extra, max_attempts=5, switch_ms=2000):
    common = ["--metadata-switch-ms", str(switch_ms), "--max-attempts", str(max_attempts)]
    return [(name, common + list(extra) + flags) for name, flags in PREVIEW_SCHEDULING]


REFILL_SCENARIOS = [
    ("uzupelnianie-wynik-gotowy-przed-reszta", [None, GOOD, (5, 0), (5, 0), None], scheduled_preview_variants()),
    ("uzupelnianie-dziala-czwarte", [None, None, None, GOOD, None], scheduled_preview_variants()),
    ("uzupelnianie-dziala-piate", [None, None, None, None, GOOD], scheduled_preview_variants()),
    ("uzupelnianie-glowne-szybkie", [GOOD, None, None, None, GOOD], scheduled_preview_variants()),
    ("uzupelnianie-brak-sprawnych", [None, None, None, None, None], scheduled_preview_variants(max_attempts=1)),
    ("uzupelnianie-sonda-chwilowa", [(8, 0), (0, 0, 1.5), (5, 0), None, GOOD],
     scheduled_preview_variants("--handoff-timeout-ms", "2500", "--handoff-candidates", "2")),
    ("uzupelnianie-1080p-dziala-czwarte", [None, None, None, GOOD, None],
     scheduled_preview_variants("--handoff-timeout-ms", "4000", "--handoff-candidates", "2", switch_ms=22000)),
    ("uzupelnianie-1080p-dziala-piate", [None, None, None, None, GOOD],
     scheduled_preview_variants("--handoff-timeout-ms", "4000", "--handoff-candidates", "2", switch_ms=22000)),
]

FRESHNESS_THRESHOLDS = [
    (f"prog-{seconds}s", ["--metadata-switch-ms", str(seconds * 1000), "--handoff-timeout-ms", "4000", "--max-attempts", "2"])
    for seconds in (22, 19)
]
FRESHNESS_SCENARIOS = [
    ("swiezosc-1080p-zapasowe-nadal-dziala", [None, None, None, GOOD, None], FRESHNESS_THRESHOLDS),
    ("swiezosc-1080p-zapasowe-zniklo", [(24, 0), (0, 0, 8), None, None, None], FRESHNESS_THRESHOLDS),
]
def refresh_comparison(switch_ms):
    common = ["--metadata-switch-ms", str(switch_ms), "--handoff-timeout-ms", "4000",
              "--handoff-candidates", "2", "--refill-preview-slots"]
    return [("bez-odswiezenia", common),
            ("odswiezenie-przy-progu", common + ["--refresh-expired-previews"])]


REFRESH_COMPARISON = refresh_comparison(22000)
REFRESH_4K_CASE = "odswiezenie-4k-zapasowe-nadal-dziala"
REFRESH_SCENARIOS = [
    ("odswiezenie-1080p-zapasowe-nadal-dziala", [None, None, None, GOOD, None], REFRESH_COMPARISON),
    ("odswiezenie-1080p-zapasowe-zniklo", [(24, 0), (0, 0, 8), None, None, None], REFRESH_COMPARISON),
    ("odswiezenie-1080p-glowne-rusza-w-trakcie", [(23, 0.2), (0, 0, 8, 23.4), None, None, None], REFRESH_COMPARISON),
    ("odswiezenie-1080p-piate-jest-swieze", [None, None, None, None, GOOD], REFRESH_COMPARISON),
    (REFRESH_4K_CASE, [None, None, None, GOOD, None], refresh_comparison(30000)),
]
ZERO_PAYLOAD_FLAGS = ["--metadata-switch-ms", "22000", "--handoff-timeout-ms", "4000",
                      "--refill-preview-slots", "--refresh-expired-previews", "--max-attempts", "1"]
ZERO_PAYLOAD_VARIANTS = [
    ("po-metadanych-czekamy", ZERO_PAYLOAD_FLAGS),
    ("potwierdzenie-przy-0-b", ZERO_PAYLOAD_FLAGS + ["--confirm-at-zero-payload"]),
]
STALLED_RANGE_FLAGS = ["--metadata-switch-ms", "1500", "--handoff-timeout-ms", "2500",
                       "--stall-ms", "2000", "--stream-preview-results", "--max-attempts", "1"]
STALLED_RANGE_VARIANTS = [
    ("blokada-zakresu-porownanie", STALLED_RANGE_FLAGS),
    ("blokada-zakresu-potwierdz", STALLED_RANGE_FLAGS + ["--confirm-stalled-range"]),
]
EMPTY_SOURCE_COMPARE = [
    ("pelny-budzet", ["--without-previews", "--max-attempts", "2"]),
    ("przenies-po-12s", ["--without-previews", "--max-attempts", "2", "--advance-empty-ms", "12000"]),
]
ZERO_PAYLOAD_SCENARIOS = [
    ("0b-metadane-sa-zapas-dziala", [(0, 27), GOOD, None, None], ZERO_PAYLOAD_VARIANTS),
    ("0b-glowne-rusza-podczas-potwierdzania", [(0, 23), (0, 1.7), None, None], ZERO_PAYLOAD_VARIANTS),
    ("0b-bez-sprawnego-zapasu", [(0, 40), None, None, None], ZERO_PAYLOAD_VARIANTS),
]
OPTIMIZATION_METADATA = {
    "sonda-dziala-czwarta": DIVERSE_METADATA,
    "sonda-dziala-piata-innego-dostawcy": DIVERSE_METADATA,
    "sonda-glowne-dziala": DIVERSE_METADATA,
    "ranking-dziala-duzy-remux": RANK_METADATA,
    "ranking-dziala-sredni-web": RANK_METADATA,
    "ranking-dziala-maly-web": RANK_METADATA,
    **{name: DIVERSE_METADATA for name, _, _ in REFILL_SCENARIOS + FRESHNESS_SCENARIOS + REFRESH_SCENARIOS + ZERO_PAYLOAD_SCENARIOS},
}
SCENARIOS = [
    ("0b-szybki-kolejny", [None, GOOD], EMPTY_SOURCE_COMPARE),
    ("0b-glowne-rusza-po-16s", [(16, 0), None], EMPTY_SOURCE_COMPARE),
    ("0b-zakres-rusza-po-16s", [(0, 16), None], EMPTY_SOURCE_COMPARE),
    ("blokada-zakresu-po-pierwszych-bajtach", [(0, 0, None, 0, 3), GOOD], STALLED_RANGE_VARIANTS),
    ("blokada-zakresu-bez-zapasu", [(0, 0, None, 0, 3), None], STALLED_RANGE_VARIANTS),
    ("blokada-zakresu-glowne-gotowe", [GOOD, GOOD], STALLED_RANGE_VARIANTS),
    *FRESHNESS_SCENARIOS,
    *REFRESH_SCENARIOS,
    *ZERO_PAYLOAD_SCENARIOS,
    *REFILL_SCENARIOS,
    ("sonda-dziala-czwarta", [None, None, None, GOOD, None], PREVIEW_PROVIDERS),
    ("sonda-dziala-piata-innego-dostawcy", [None, None, None, None, GOOD], PREVIEW_PROVIDERS),
    ("sonda-glowne-dziala", [GOOD, GOOD, GOOD, GOOD, GOOD], PREVIEW_PROVIDERS),
    ("ranking-dziala-duzy-remux", [GOOD, None, None], RANKINGS),
    ("ranking-dziala-sredni-web", [None, GOOD, None], RANKINGS),
    ("ranking-dziala-maly-web", [None, None, GOOD], RANKINGS),
    ("pierwsze-niedostepne", [None, GOOD, None, None], THRESHOLDS + [HANDOFF]),
    ("pierwsze-szybkie", [GOOD, GOOD, None, None], HANDOFF_COMPARISON),
    ("pierwsze-metadane-po-12s", [(12, 0), GOOD, None, None], THRESHOLDS),
    ("pierwsze-niedostepne-zapasowe-wolniejsze", [None, (2, 1), None, None],
     HANDOFF_COMPARISON + [("potwierdzenie-1s", METADATA[1] + ["--handoff-timeout-ms", "1000"])]),
    ("cztery-niedostepne", [None, None, None, None], [BASELINE, METADATA]),
    ("dopiero-piate-dziala", [None, None, None, None, GOOD], HANDOFF_COMPARISON),
    ("bez-zapasowego-metadane-po-32s", [(32, 0)], [BASELINE, OBSERVE]),
    ("bez-zapasowego-dane-po-48s", [(0, 48)], [BASELINE, OBSERVE]),
    ("zastoj-zakresu-po-metadanych", [(5, 25), GOOD, None, None], STALLS),
    ("sondy-pierwsze-szybkie", [GOOD, GOOD, GOOD, GOOD], WIDTHS),
    ("sondy-dopiero-czwarte-dziala", [None, None, None, GOOD], WIDTHS),
    ("zastoj-ze-swieza-alternatywa", [(5, 25), (3, 1.5), None, None], STALLS),
    ("wymagany-zakres-rusza-po-16s", [(5, 11), GOOD, None, None], STALLS),
    ("zapasowe-znika-po-sondzie", [(17, 0), (0, 0, 8)], HANDOFF_COMPARISON + [THRESHOLDS[-1]]),
    ("zapasowe-nadal-dostepne", [(17, 0), GOOD, None, None], HANDOFF_COMPARISON + [THRESHOLDS[-1]]),
    ("zapasowe-wygasa-gdy-pierwsze-martwe", [None, (0, 0, 8)], HANDOFF_COMPARISON),
    ("zapasowe-potwierdza-tylko-metadane", [(17, 0), (0, 8), None, None], HANDOFF_COMPARISON),
    ("zapasowe-znika-glowne-rusza-po-22s", [(22, 0), (0, 0, 8)], [BASELINE, THRESHOLDS[-1],
      ("potwierdzenie-4s-prog-20s", THRESHOLDS[-1][1] + ["--handoff-timeout-ms", "4000"])]),
    ("zapasowe-wraca-po-22s", [None, (0, 0, 8, 22)], HANDOFF_COMPARISON),
    ("pierwsze-zapasowe-znika-drugie-dziala", [None, (0, 0, 8), GOOD, None], HANDOFF_SEQUENCE),
    ("glowne-gotowe-podczas-wolnego-potwierdzenia", [(16, 0), (2, 1), None, None], HANDOFF_COMPARISON),
    ("potwierdzenie-trwa-po-limicie-glownego", [None, (2, 1), None, None], [BASELINE,
      ("potwierdzenie-4s-prog-23s", ["--metadata-switch-ms", "23000", "--handoff-timeout-ms", "4000"])]),
    ("oba-zapasowe-dzialaja", [None, GOOD, GOOD, None], HANDOFF_SEQUENCE),
    ("pierwsze-znika-drugie-wolniejsze", [None, (0, 0, 8), (2, 1), None], HANDOFF_SEQUENCE),
    ("pierwsze-znika-drugie-tylko-metadane", [(22, 0), (0, 0, 8), (0, 8), None], HANDOFF_SEQUENCE),
    ("oba-zapasowe-znikaja", [(22, 0), (0, 0, 8), (0, 0, 8), None], HANDOFF_SEQUENCE),
    ("glowne-wygrywa-podczas-drugiego-potwierdzenia", [(20, 0), (0, 0, 8), (2, 1), None], HANDOFF_SEQUENCE),
    ("drugie-potwierdzenie-ma-krotszy-budzet", [None, (0, 0, 8), (2, 1), None], [HANDOFF,
      ("dwa-potwierdzenia-prog-19s", ["--metadata-switch-ms", "19000", "--handoff-timeout-ms", "4000",
                                      "--handoff-candidates", "2"])]),
]


def run_test_process(command, timeout, extra_env=None):
    with tempfile.TemporaryDirectory(prefix="pajdflix-source-lab-") as directory:
        env = {**os.environ, **(extra_env or {}), "TMP": directory, "TEMP": directory, "TMPDIR": directory}
        return subprocess.run(command, timeout=timeout, env=env, capture_output=True,
                              text=True, encoding="utf-8", errors="replace")


def run_case(args, case, stem, variant, flags, repetition, data_type, position, discovery_error=""):
    session = {
        "typ_danych": data_type, "id": case["id"], "scenariusz": case["name"],
        "powtorzenie": repetition, "wariant": variant, "kolejnosc": position,
        "stan_startu": "zimny_tester",
    }
    if discovery_error:
        return session, [], discovery_error, ""

    spec = stem.with_suffix(".json")
    result = stem.with_suffix(".csv")
    spec.write_text(json.dumps({"cases": [case]}), encoding="utf-8")
    status = ""
    exit_code = ""
    try:
        completed = run_test_process([
            str(args.exe), "--suite", str(spec), "--csv", str(result), *flags,
        ], timeout=args.timeout)
        exit_code = completed.returncode
        if exit_code:
            status = "blad_procesu"
    except subprocess.TimeoutExpired:
        status = "timeout_testera"
    except OSError:
        status = "blad_uruchomienia_testera"

    rows = []
    if result.is_file():
        with result.open(encoding="utf-8-sig", errors="replace", newline="") as file:
            for row in csv.DictReader(file, delimiter=";"):
                valid_timing = row.get("wynik") != "probki_dostepne" or (
                    row.get("decyzja_od_poczatku_ms") or ""
                ).isdecimal()
                if (None in row or None in row.values() or row.get("id") != case["id"]
                        or not row.get("wynik") or not valid_timing):
                    status = status or "niepelny_raport"
                    break
                rows.append(dict(typ_danych=data_type, scenariusz=case["name"],
                                 powtorzenie=repetition, wariant=variant, kolejnosc=position, **row))
    if rows and rows[-1]["wynik"] == "storage_full":
        status = "storage_full"
    if not status:
        status = rows[-1]["wynik"] if rows else "brak_raportu"
    print(case["name"], repetition, variant, status, flush=True)
    return session, rows, status, exit_code


def run_scenario(args, index, scenario):
    name, signals, variants = scenario
    rows = []
    for repetition in range(1, args.repetitions + 1):
        order = variants if (index + repetition) % 2 else reversed(variants)
        with fixture(signals) as (streams, reset):
            for stream, metadata in zip(streams, OPTIMIZATION_METADATA.get(name, ())):
                stream.update(metadata)
            case = {"id": "tt0000001", "name": name, "kind": "movie", "streams": streams}
            if name == REFRESH_4K_CASE:
                case["quality"] = "4K"
                for stream in streams:
                    stream["name"] = "2160p WEB-DL"
            elif name in OPTIMIZATION_METADATA:
                case["quality"] = "1080p"
            for position, (variant, flags) in enumerate(order, 1):
                stem = args.output / f"{name}-{repetition}-{variant}"
                reset()
                rows.append(run_case(args, case, stem, variant, flags, repetition, "syntetyczne_loopback", position))
    return rows


def run_catalog(args, cases):
    snapshot = args.output / "lista-zrodel.json"
    discovery_csv = args.output / "pobieranie-listy.csv"
    discovery_error = "blad_listy_zrodel"
    try:
        subprocess.run([
            str(args.exe), "--suite", str(args.suite), "--csv", str(discovery_csv),
            "--rank-only", "--save-suite", str(snapshot),
        ], timeout=max(args.timeout, 20 * len(cases)))
    except subprocess.TimeoutExpired:
        discovery_error = "timeout_listy_zrodel"
    except OSError:
        discovery_error = "blad_uruchomienia_testera"
    frozen_cases = {}
    if snapshot.is_file():
        try:
            frozen_cases = {case["id"]: case for case in json.loads(snapshot.read_text(encoding="utf-8"))["cases"]}
        except (json.JSONDecodeError, KeyError):
            discovery_error = "niepelna_lista_zrodel"
    failed_addons = set()
    if discovery_csv.is_file():
        with discovery_csv.open(encoding="utf-8-sig", newline="") as file:
            failed_addons = {row["id"] for row in csv.DictReader(file, delimiter=";")
                             if row.get("wynik") == "dodatki_nie_odpowiedzialy"}
    variants = catalog_variants(args.variant)
    for repetition in range(1, args.repetitions + 1):
        for index, case in enumerate(cases, 1):
            order = variants if (index + repetition) % 2 else reversed(variants)
            for position, (variant, flags) in enumerate(order, 1):
                stem = args.output / f"tytul-{index}-{repetition}-{variant}"
                frozen = frozen_cases.get(case["id"])
                error = ""
                if frozen is None:
                    error = "dodatki_nie_odpowiedzialy" if case["id"] in failed_addons else discovery_error
                yield [run_case(args, frozen if frozen is not None else case, stem, variant, flags,
                                repetition, "zrodla_sieciowe", position, error)]


def session_rows(results):
    for session, attempts, status, exit_code in results:
        success = next((row for row in attempts if row["wynik"] == "probki_dostepne"), None)
        elapsed = int(success["decyzja_od_poczatku_ms"]) if success else None
        yield {
            **session,
            "wynik": status,
            "kod_procesu": exit_code,
            "czas_do_probek_ms": elapsed,
            "probki_do_30s": int(elapsed is not None and elapsed <= 30_000),
            "probki_do_60s": int(elapsed is not None and elapsed <= 60_000),
            "probki_do_120s": int(elapsed is not None and elapsed <= 120_000),
            "liczba_prob": len(attempts),
            "liczba_potwierdzen": sum(int(row["liczba_potwierdzen"]) for row in attempts
                                     if (row.get("liczba_potwierdzen") or "").isdecimal()),
            "zrodlo_wygrywajace": success.get("zrodlo_wygrywajace", "") if success else "",
            "pierwsza_decyzja_ms": attempts[0]["decyzja_od_poczatku_ms"] if attempts else "",
            "koniec_sesji_ms": attempts[-1]["decyzja_od_poczatku_ms"] if attempts else "",
        }


def selected_variants(variants, requested):
    return [variant for variant in variants if not requested or variant[0] in requested]


def catalog_variants(requested):
    return selected_variants(CATALOG_VARIANTS, requested) if requested else HANDOFF_SEQUENCE


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=lambda path: Path(path).resolve())
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--repetitions", default=1, type=int)
    parser.add_argument("--workers", default=1, type=int)
    parser.add_argument("--timeout", default=240, type=int, help="limit procesu testowego w sekundach")
    parser.add_argument("--suite", type=Path)
    parser.add_argument("--scenario", action="append", choices=[case[0] for case in SCENARIOS])
    parser.add_argument("--variant", action="append",
                        choices=sorted({label for _, _, variants in SCENARIOS for label, _ in variants}))
    args = parser.parse_args()
    if args.repetitions < 1 or args.workers < 1 or args.timeout < 1:
        parser.error("repetitions, workers and timeout must be positive")
    if args.suite and (args.scenario or args.workers != 1):
        parser.error("catalog A/B runs one case at a time and uses cases from the suite")
    if args.suite and set(args.variant or ()) - {label for label, _ in CATALOG_VARIANTS}:
        parser.error("selected variant is only available in local scenarios")
    scenarios = [
        (index, (name, signals, selected_variants(variants, args.variant)))
        for index, (name, signals, variants) in enumerate(SCENARIOS)
        if not args.scenario or name in args.scenario
    ]
    scenarios = [(index, case) for index, case in scenarios if case[2]]
    if not args.suite and not scenarios:
        parser.error("no variants match the selected scenarios")
    cases = []
    if args.suite:
        cases = json.loads(args.suite.read_text(encoding="utf-8-sig"))["cases"]
        ids = [case["id"] for case in cases]
        if not ids or len(ids) != len(set(ids)):
            parser.error("catalog suite must contain distinct case IDs; use --repetitions for repeats")
    with args.exe.open("rb") as file:
        exe_hash = hashlib.file_digest(file, "sha256").hexdigest()
    args.output.mkdir(parents=True)
    variants = catalog_variants(args.variant)
    plan = [{"id": case["id"], "warianty": dict(variants)} for case in cases] if args.suite else [
        {"scenariusz": name, "warianty": dict(variants)} for _, (name, _, variants) in scenarios
    ]
    (args.output / "plan-A-B.json").write_text(json.dumps({
        "exe_sha256": exe_hash, "exe": str(args.exe), "powtorzenia": args.repetitions,
        "sha256_zestawu": hashlib.sha256(args.suite.read_bytes()).hexdigest() if args.suite else None,
        "rownolegle_scenariusze": args.workers, "limit_procesu_s": args.timeout,
        "sesje_zaplanowane": args.repetitions * sum(len(case["warianty"]) for case in plan),
        "przypadki": plan,
    }, ensure_ascii=False, indent=2), encoding="utf-8")
    if args.suite:
        write_results(args.output, run_catalog(args, cases))
        return
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        jobs = [
            pool.submit(run_scenario, args, index, case) for index, case in scenarios
        ]
        write_results(args.output, (job.result() for job in as_completed(jobs)))


def write_results(output, batches):
    attempt_writer = session_writer = None
    with (output / "proby-A-B.csv").open("w", encoding="utf-8-sig", newline="") as attempt_file, \
            (output / "sesje-A-B.csv").open("w", encoding="utf-8-sig", newline="") as session_file:
        for batch in batches:
            for _, rows, _, _ in batch:
                if rows and attempt_writer is None:
                    attempt_writer = csv.DictWriter(attempt_file, fieldnames=list(rows[0]), delimiter=";")
                    attempt_writer.writeheader()
                if rows:
                    attempt_writer.writerows(rows)
            for session in session_rows(batch):
                if session_writer is None:
                    session_writer = csv.DictWriter(session_file, fieldnames=list(session), delimiter=";")
                    session_writer.writeheader()
                session_writer.writerow(session)
            attempt_file.flush()
            session_file.flush()


if __name__ == "__main__":
    main()
