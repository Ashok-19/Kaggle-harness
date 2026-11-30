# Loaded by the Colab CLI processes the harness starts (PYTHONPATH; docs/colab.md "DNS").
# Some routers refuse names under colab.dev, where every Colab runtime is reached. When the
# system resolver fails for such a name, look it up over DNS-over-HTTPS at Google (by IP, so no
# other lookup is needed) instead. Nothing changes for any other name or when the system works.
import json as _json
import socket as _socket
import ssl as _ssl
import urllib.request as _ureq

_orig = _socket.getaddrinfo
_cache = {}


def _doh(host):
    if host in _cache:
        return _cache[host]
    ips = []
    for url in ("https://8.8.8.8/resolve?name=%s&type=A" % host, "https://1.1.1.1/dns-query?name=%s&type=A" % host):
        try:
            req = _ureq.Request(url, headers={"accept": "application/dns-json"})
            with _ureq.urlopen(req, timeout=10, context=_ssl.create_default_context()) as r:
                data = _json.loads(r.read().decode())
            ips = [a["data"] for a in data.get("Answer", []) if a.get("type") == 1]
            if ips:
                break
        except Exception:
            continue
    _cache[host] = ips
    return ips


def _getaddrinfo(host, port, family=0, type=0, proto=0, flags=0):
    try:
        return _orig(host, port, family, type, proto, flags)
    except _socket.gaierror:
        h = host.decode() if isinstance(host, bytes) else (host or "")
        if not h.endswith(".colab.dev"):
            raise
        ips = _doh(h)
        if not ips:
            raise
        out = []
        for ip in ips:
            out.extend(_orig(ip, port, _socket.AF_INET, type, proto, flags | _socket.AI_NUMERICHOST))
        return out


_socket.getaddrinfo = _getaddrinfo
