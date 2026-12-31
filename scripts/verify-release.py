#!/usr/bin/env python3
import contextlib
import os
import pathlib
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import time

binary = pathlib.Path(sys.argv[1]).resolve()
curl = shutil.which("curl")
openssl = shutil.which("openssl")
assert curl and openssl


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def request(origin, *options):
    return subprocess.run(
        [curl, "--silent", "--show-error", "--noproxy", "*", "--max-time", "3",
         "--output", os.devnull, "--write-out", "%{http_code} %{http_version}",
         *options, origin], capture_output=True, text=True
    )


def ready(origin, *options):
    for _ in range(100):
        result = request(origin, *options)
        if result.returncode == 0:
            assert result.stdout.startswith("200 "), result.stdout
            return result.stdout
        time.sleep(.025)
    raise RuntimeError("standalone listener never became ready")


def verify_slow_download(stream, authority, expected, idle_seconds):
    def frame(kind, flags, stream_id, payload):
        return (len(payload).to_bytes(3, "big") + bytes([kind, flags])
                + stream_id.to_bytes(4, "big") + payload)

    # Limit the stream to five windows so the transfer outlasts the idle timeout.
    window = (len(expected) + 4) // 5
    settings = frame(4, 0, 0, b"\x00\x04" + window.to_bytes(4, "big"))
    # HPACK indexed GET, https, / and literal :authority.
    headers = frame(1, 5, 1, b"\x82\x87\x84\x01" + bytes([len(authority)]) + authority)
    stream.sendall(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n" + settings + headers)

    received = bytearray()
    with stream.makefile("rb") as reader:
        while True:
            header = reader.read(9)
            assert len(header) == 9, f"HTTP/2 closed after {len(received)}/{len(expected)} bytes"
            size = int.from_bytes(header[:3], "big")
            kind, flags = header[3:5]
            payload = reader.read(size)
            assert len(payload) == size, "truncated HTTP/2 frame"
            if kind == 4 and not flags & 1:  # SETTINGS
                stream.sendall(frame(4, 1, 0, b""))
            if kind == 0:  # DATA
                received.extend(payload)
                if flags & 1:  # END_STREAM
                    break
                time.sleep(idle_seconds / 3)
                credit = size.to_bytes(4, "big")
                stream.sendall(frame(8, 0, 0, credit) + frame(8, 0, 1, credit))
    assert received == expected, "slow HTTP/2 download differs from normal download"


@contextlib.contextmanager
def run(path, settings, sig=signal.SIGTERM):
    with subprocess.Popen(
        [path], cwd=path.parent, env={"PATH": "/nonexistent", **settings},
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True
    ) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.send_signal(sig)
            try:
                assert process.wait(timeout=28) == 0, process.stderr.read()
            except subprocess.TimeoutExpired:
                process.kill()
                raise


with tempfile.TemporaryDirectory(prefix="weatherkit-release.") as directory:
    directory = pathlib.Path(directory)
    isolated = directory / "weatherkit"
    shutil.copy2(binary, isolated)
    tcp = port()
    with run(isolated, {"PORT": str(tcp), "MAX_REQUEST_BYTES": "8",
                        "MAX_CONCURRENT_REQUESTS": "1"}, signal.SIGINT) as process:
        url = f"http://127.0.0.1:{tcp}"
        assert ready(url + "/", "--http1.1") == "200 1.1"
        if sys.platform.startswith("linux"):
            # A wildcard listener would also accept connections on this loopback address.
            with socket.socket() as probe:
                probe.settimeout(1)
                assert probe.connect_ex(("127.0.0.2", tcp)) != 0
        assert request(url + "/modules/../index.md", "--path-as-is").stdout == "404 1.1"
        weather = url + "/api/v2/weather/private-location?"
        invalid_settings = [
            ("API.QWeather.Host[0]=private.example", "$argument;",
             "source=query field=API.QWeather.Host reason=invalid-type"),
            ("API.QWeather.Token[0]=private-token", "$argument:",
             "source=query field=API.QWeather.Token reason=invalid-type"),
            ("DataSets[128]=private-item", "$argument:",
             "source=query field=DataSets reason=index-out-of-range"),
            ("Weather.private-key.constructor=x", "$argument:",
             "source=query field=Weather reason=reserved-key"),
            ("Weather" + ".private-key" * 32 + "=x", "$argument:",
             "source=query field=Weather reason=path-too-deep"),
            ("A&" * 1024 + "DataSets=x", "$argument:",
             "source=query field=DataSets reason=argument-budget"),
            ("", "$argument: " + "A&" * 1024 + "Weather=x",
             "source=header field=Weather reason=argument-budget"),
            ("", "$argument: 非 ASCII",
             "source=header field=$argument reason=invalid-header-encoding"),
        ]
        for query, header, _ in invalid_settings:
            assert request(weather + query, "--globoff", "-H", header).stdout == "400 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n")
            time.sleep(.05)
            assert request(url + "/").stdout == "200 1.1"
            assert request(url + "/", "--data-binary", "abc").stdout == "503 1.1"
            stream.sendall(b"5\r\n56789\r\n0\r\n\r\n")
            assert b" 413 " in stream.recv(1024)
        assert request(url + "/").stdout == "200 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\n\r\n12")
            time.sleep(.05)
            assert request(url + "/").stdout == "200 1.1"
            process.send_signal(signal.SIGINT)
            time.sleep(.05)
            assert request(url + "/").returncode != 0
            stream.sendall(b"34")
            assert b" 200 " in stream.recv(4096)
            assert process.wait(timeout=5) == 0
        logs = process.stderr.read()
        assert "level=INFO" not in logs and "level=DEBUG" not in logs, logs
        assert "level=WARN" in logs and "level=ERROR" in logs, logs
        assert "status=503" in logs and "failed=inbound-body-concurrency" in logs, logs
        assert "private-" not in logs and "private.example" not in logs and "client=" not in logs, logs
        failures = [line.split(" failed=settings ", 1)[1] for line in logs.splitlines()
                    if " failed=settings " in line]
        assert failures == [expected for _, _, expected in invalid_settings], failures

    for level, redact in [("OFF", "false"), ("ERROR", "false"), ("INFO", "false"),
                          ("DEBUG", None), ("DEBUG", "false"), ("ALL", "true")]:
        tcp = port()
        settings = {"HOST": "127.0.0.1", "PORT": str(tcp), "LOG_LEVEL": level}
        if redact is not None:
            settings["LOG_REDACT"] = redact
        with run(isolated, settings) as process:
            url = f"http://127.0.0.1:{tcp}"
            assert ready(url + "/") == "200 1.1"
            alert = url + "/api/v1/weatherAlerts?ids=private-id&API.QWeather.Token=private-query"
            assert request(alert, "-H", "Authorization: Bearer private-auth",
                           "-H", "Cookie: test=private-cookie", "-H", "X-Forwarded-For: 192.0.2.1",
                           "-H", 'X-Example: "private-quote"\\path\tend',
                           "--data-binary", "private-body\nsecond-line").stdout == "200 1.1"
            process.terminate()
            _, logs = process.communicate(timeout=5)
        if level in ("OFF", "ERROR"):
            assert not logs, logs
            continue
        assert "level=WARN request_id=2 event=alert_lookup reason=unsupported-identifier" in logs, logs
        assert "level=INFO request_id=2 event=alerts count=0" in logs, logs
        assert logs.count("event=request method=POST route=/api/v1/weatherAlerts status=200 ") == 1, logs
        assert all(line.startswith("time=") for line in logs.splitlines()), logs
        if level == "INFO":
            assert "level=DEBUG" not in logs, logs
        else:
            assert "level=DEBUG request_id=2 event=body stage=request bytes=24" in logs, logs
            assert "event=settings_resolved " in logs, logs
        if level == "DEBUG" and redact == "false":
            assert f'event=url stage=request url="{alert}"' in logs, logs
            assert 'name=authorization value="Bearer private-auth"' in logs, logs
            assert 'name=cookie value="test=private-cookie"' in logs, logs
            assert r'name=x-example value="\"private-quote\"\\path\tend"' in logs, logs
            assert 'data="private-body\\nsecond-line"' in logs, logs
            assert 'event=settings data=' in logs and r'\"Token\":\"private-query\"' in logs, logs
            assert 'stage=response name=content-type value="application/json"' in logs, logs
            assert 'event=body stage=response bytes=2 encoding=utf8 data="[]"' in logs, logs
        else:
            assert "private-" not in logs and "192.0.2.1" not in logs and " data=" not in logs, logs

    for name, value in [("LOG_REDACT", "typo"), ("CLIENT_IP_HEADER", "typo"),
                        ("ALERT_REQUESTS_PER_MINUTE", "0"), ("ALERT_REQUESTS_PER_MINUTE_PER_IP", "0"),
                        ("MAX_CONNECTIONS", "0"), ("CONNECTION_IDLE_TIMEOUT_MS", "0")]:
        invalid = subprocess.run([isolated], env={name: value}, capture_output=True, timeout=3)
        assert invalid.returncode and name.encode() in invalid.stderr

    proxy_config = directory / "proxy.json"
    proxy_config.write_text('{"Server":{"TrustedProxyIPs":["127.0.0.1"]}}')
    for options, trusted in [
        ({}, False),
        ({"WEATHERKIT_CONFIG": str(proxy_config)}, True),
        ({"WEATHERKIT_CONFIG": str(proxy_config), "TRUSTED_PROXY_IPS": ""}, False),
        ({"TRUSTED_PROXY_IPS": "127.0.0.1", "CLIENT_IP_HEADER": "cf-connecting-ip"}, True),
    ]:
        tcp = port()
        url = f"http://127.0.0.1:{tcp}/"
        with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "TRUST_PROXY": "true", **options}):
            ready(url)
            module = subprocess.check_output([
                curl, "-fsS", "--noproxy", "*", "--max-time", "3",
                "-H", "X-Forwarded-Host: weather.example", "-H", "X-Forwarded-Proto: https",
                url + "modules/WeatherKit.sgmodule",
            ], text=True)
            expected = "https://weather.example/" if trusted else url
            assert expected + "api/v3/weather/" in module

    for mode in ("module", "hono"):
        tcp = port()
        url = f"http://127.0.0.1:{tcp}"
        with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "ARGUMENT_MODE": mode,
                            "ALERT_REQUESTS_PER_MINUTE_PER_IP": "2",
                            "QWEATHER_HOST": "private.example"}) as process:
            assert ready(url + "/") == "200 1.1"
            for page in ["/", "/index.md"]:
                page_body = subprocess.check_output([curl, "-fsS", "--noproxy", "*", "--max-time", "3", url + page])
                assert b"private.example" not in page_body
            alerts = url + "/api/v1/weatherAlerts?ids="
            assert request(alerts + "private-id&API.QWeather.Host=private.example").stdout == "200 1.1"
            assert request(alerts + "32.125,119.5", "-H", "$argument: API.QWeather.Host=https://private.example").stdout == "200 1.1"
            assert request(alerts + "32.125,119.5", "-H", "X-Forwarded-For: 192.0.2.9").stdout == "429 1.1"
            process.terminate()
            assert process.wait(timeout=5) == 0
            logs = process.stderr.read()
        reason = "invalid-host" if mode == "module" else "host-not-allowed"
        assert logs.count("field=API.QWeather.Host") == 1, logs
        assert "failed=alert-rate-limit" in logs, logs
        assert f"event=provider target=QWeather.WeatherAlert field=API.QWeather.Host reason={reason}" in logs, logs
        assert "private.example" not in logs and "failed=settings" not in logs, logs

    tcp = port()
    with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "ARGUMENT_MODE": "hono",
                        "QWEATHER_HOST": "example.xy.qweatherapi.com"}):
        assert ready(f"http://127.0.0.1:{tcp}/") == "200 1.1"

    cert = directory / "cert.pem"
    key = directory / "key.pem"
    subprocess.run(
        [openssl, "req", "-x509", "-noenc", "-newkey", "rsa:2048", "-days", "1",
         "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
         "-out", cert, "-keyout", key], stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, check=True
    )
    tcp = port()
    tls_url = f"https://127.0.0.1:{tcp}/"
    idle_ms = 800
    with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "HTTP2": "true",
                        "MAX_CONNECTIONS": "1", "CONNECTION_IDLE_TIMEOUT_MS": str(idle_ms),
                        "TLS_CERT_FILE": str(cert), "TLS_KEY_FILE": str(key)}):
        assert ready(tls_url, "--http2", "--cacert", str(cert)) == "200 2"
        assert request(tls_url, "--http1.1", "--cacert", str(cert)).stdout == "200 1.1"
        module = subprocess.check_output([
            curl, "--fail", "--silent", "--show-error", "--noproxy", "*", "--max-time", "3",
            "--http2", "--cacert", str(cert), tls_url + "modules/WeatherKit.sgmodule",
        ], text=True)
        assert tls_url + "api/v3/weather/" in module
        groups = subprocess.run([openssl, "list", "-tls-groups"], capture_output=True, text=True)
        hybrid = "X25519MLKEM768" in groups.stdout
        if hybrid:
            subprocess.run([openssl, "s_client", "-connect", f"127.0.0.1:{tcp}", "-tls1_3",
                            "-groups", "X25519MLKEM768", "-CAfile", cert, "-verify_return_error",
                            "-verify_ip", "127.0.0.1"], input=b"", capture_output=True, check=True, timeout=3)
        assert request(tls_url, "--cacert", str(cert), "--http1.1", "--tls-max", "1.2").stdout == "200 1.1"

        context = ssl.create_default_context(cafile=str(cert))
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.set_alpn_protocols(["h2"])
        with socket.create_connection(("127.0.0.1", tcp), timeout=3) as raw:
            with context.wrap_socket(raw, server_hostname="127.0.0.1") as idle:
                assert idle.selected_alpn_protocol() == "h2"
                # HTTP/2 preface and empty SETTINGS, with no open request streams.
                idle.sendall(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n" + b"\0\0\0\x04" + bytes(5))
                start = time.monotonic()
                assert request(tls_url, "--http2", "--cacert", str(cert)).stdout == "200 2"
                assert time.monotonic() - start >= .4, "second connection admitted before idle expiry"
                while idle.recv(4096):
                    pass

        expected = subprocess.check_output([
            curl, "-fsS", "--noproxy", "*", "--max-time", "3", "--http2", "--cacert", cert, tls_url,
        ])
        with socket.create_connection(("127.0.0.1", tcp), timeout=3) as raw:
            with context.wrap_socket(raw, server_hostname="127.0.0.1") as slow:
                verify_slow_download(slow, f"127.0.0.1:{tcp}".encode(), expected, idle_ms / 1000)

        context.set_alpn_protocols(["http/1.1"])
        with socket.create_connection(("127.0.0.1", tcp), timeout=3) as raw:
            with context.wrap_socket(raw, server_hostname="127.0.0.1") as busy:
                busy.sendall(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\n\r\n12")
                time.sleep(1)
                busy.sendall(b"34")
                assert b" 200 " in busy.recv(4096), "idle timer interrupted active request"

    unix = directory / "weatherkit.sock"
    with socket.socket(socket.AF_UNIX) as stale:
        stale.bind(str(unix))
    with run(isolated, {"HOST": "invalid", "PORT": "1", "SOCKET_PATH": str(unix)}):
        assert ready("http://localhost/", "--unix-socket", str(unix)) == "200 1.1"
        assert unix.stat().st_mode & 0o777 == 0o660
    assert not unix.exists()
    unix.write_text("preserve")
    failure = subprocess.run([isolated], cwd=directory, env={"SOCKET_PATH": str(unix)}, capture_output=True)
    assert failure.returncode and unix.read_text() == "preserve"
    print("Isolated release verified log levels, redaction, settings diagnostics, proxy trust, HTTP/1.1, "
          "TLS HTTP/2, UDS, chunked limits, upload isolation, alert quotas, idle expiry, slow download, SIGINT and SIGTERM")
    print("X25519MLKEM768 handshake verified" if hybrid else "Hybrid handshake skipped by local OpenSSL")
