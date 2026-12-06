#!/usr/bin/env python3
# Modified by GIA Consulting. TEST ONLY: a minimal stand-in for the CortenDesk management API,
# signing with the public test seed (32 bytes of 0x42). Never use this key anywhere real.
#
#   python3 -I mock_console.py --port 18480 --device-id 10001 --device-uuid B64 \
#       --jobs jobs.json --log events.jsonl
#
# jobs.json: [{"action": "agent.ping", "params": {}}, {"action": "...", "tamper": true}, ...]
# A job with "file": "path" is served at /api/mgmt/download/<job_id>.
import argparse, base64, hashlib, json, os, secrets, sys, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization

SEED = bytes([0x42]) * 32
KEY = Ed25519PrivateKey.from_private_bytes(SEED)
PUB = KEY.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
KID = hashlib.sha256(PUB).hexdigest()[:8]
CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def ulid():
    t = int(time.time() * 1000)
    n = (t << 80) | int.from_bytes(secrets.token_bytes(10), "big")
    return "".join(CROCKFORD[(n >> (5 * i)) & 31] for i in reversed(range(26)))


class State:
    lock = threading.Lock()
    token = None
    jobs = []  # dicts: job_id, envelope, acked, file
    reports = {}
    uploads = {}


def log_event(kind, **kw):
    with State.lock:
        with open(ARGS.log, "a") as f:
            f.write(json.dumps({"t": time.time(), "kind": kind, **kw}) + "\n")


def make_jobs(specs):
    now = int(time.time())
    for spec in specs:
        job_id = ulid()
        params = spec.get("params", {})
        if "file" in spec:
            data = open(spec["file"], "rb").read()
            params = dict(params, url_path=f"/api/mgmt/download/{job_id}",
                          sha256=spec.get("sha256", hashlib.sha256(data).hexdigest()), size=len(data))
        payload = {"v": 1, "job_id": job_id, "device_id": spec.get("device_id", ARGS.device_id),
                   "device_uuid": ARGS.device_uuid, "action": spec["action"], "params": params,
                   "issued_at": now, "expires_at": now + spec.get("ttl", 600), "issuer": "mock"}
        raw = json.dumps(payload, separators=(",", ":")).encode()
        sig = KEY.sign(raw)
        if spec.get("tamper"):
            raw = raw.replace(b'"mock"', b'"evil"')
        env = {"kid": KID, "payload": base64.b64encode(raw).decode(), "sig": base64.b64encode(sig).decode()}
        State.jobs.append({"job_id": job_id, "action": spec["action"], "envelope": env, "acked": False,
                           "file": spec.get("file")})


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""

    def send(self, code, obj, ctype="application/json"):
        data = obj if isinstance(obj, bytes) else (obj if isinstance(obj, str) else json.dumps(obj)).encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def bearer_ok(self):
        return State.token and self.headers.get("Authorization") == f"Bearer {State.token}"

    def do_POST(self):
        raw = self.body()
        p = self.path
        if p == "/api/sysinfo":
            log_event("sysinfo", body=json.loads(raw))
            return self.send(200, "SYSINFO_UPDATED", "text/plain")
        if p == "/api/heartbeat":
            hb = json.loads(raw)
            log_event("heartbeat", body=hb)
            reply = {"modified_at": 0}
            with State.lock:
                pending = [j["envelope"] for j in State.jobs if not j["acked"]][:10]
            mg = {"v": 1, "jobs": pending}
            if not State.token:
                mg["enroll"] = 1
            if pending or not State.token:
                reply["gia_mgmt"] = mg
            return self.send(200, reply)
        if p == "/api/mgmt/enroll":
            b = json.loads(raw)
            log_event("enroll", body=b)
            if State.token:
                return self.send(200, {"error": "already_enrolled"})
            State.token = base64.urlsafe_b64encode(secrets.token_bytes(32)).decode().rstrip("=")
            return self.send(200, {"token": State.token})
        if not self.bearer_ok():
            return self.send(401, {"error": "bad token"})
        if p == "/api/mgmt/report":
            r = json.loads(raw)
            log_event("report", body=r)
            with State.lock:
                State.reports.setdefault(r["job_id"], []).append(r["state"])
                for j in State.jobs:
                    if j["job_id"] == r["job_id"]:
                        j["acked"] = True
            return self.send(200, {"ok": True})
        if p == "/api/mgmt/telemetry":
            log_event("telemetry", body=json.loads(raw))
            return self.send(200, {"ok": True})
        if p.startswith("/api/mgmt/upload/"):
            State.uploads[p.rsplit("/", 1)[1]] = raw
            log_event("upload", job_id=p.rsplit("/", 1)[1], size=len(raw), sha256=hashlib.sha256(raw).hexdigest())
            return self.send(200, {"ok": True})
        self.send(404, {"error": "not found"})

    def do_GET(self):
        if self.path.startswith("/api/mgmt/download/") and self.bearer_ok():
            jid = self.path.rsplit("/", 1)[1]
            for j in State.jobs:
                if j["job_id"] == jid and j["file"]:
                    return self.send(200, open(j["file"], "rb").read(), "application/octet-stream")
        self.send(404, {"error": "not found"})


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=18480)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--device-id", default="10001")
    ap.add_argument("--device-uuid", default="Z2lhLXZlY3Rvci1kZXZpY2U=")
    ap.add_argument("--jobs", default=None)
    ap.add_argument("--log", default="events.jsonl")
    ARGS = ap.parse_args()
    if ARGS.jobs:
        make_jobs(json.load(open(ARGS.jobs)))
    print(f"pubkey {base64.b64encode(PUB).decode()} kid {KID}", flush=True)
    ThreadingHTTPServer((ARGS.bind, ARGS.port), H).serve_forever()
