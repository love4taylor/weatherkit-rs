#!/usr/bin/env python3
import contextlib
import os
import pathlib
import shutil
import signal
import socket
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
    with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "MAX_REQUEST_BYTES": "8",
                        "MAX_CONCURRENT_REQUESTS": "1"}, signal.SIGINT) as process:
        url = f"http://127.0.0.1:{tcp}"
        assert ready(url + "/", "--http1.1") == "200 1.1"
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
            ("", "$argument: 非 ASCII",
             "source=header field=$argument reason=invalid-header-encoding"),
        ]
        for query, header, _ in invalid_settings:
            assert request(weather + query, "--globoff", "-H", header).stdout == "400 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n")
            time.sleep(.05)
            assert request(url + "/").stdout == "503 1.1"
            stream.sendall(b"5\r\n56789\r\n0\r\n\r\n")
            assert b" 413 " in stream.recv(1024)
        assert request(url + "/").stdout == "200 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\n\r\n12")
            time.sleep(.05)
            assert request(url + "/").stdout == "503 1.1"
            process.send_signal(signal.SIGINT)
            time.sleep(.05)
            assert request(url + "/").returncode != 0
            stream.sendall(b"34")
            assert b" 200 " in stream.recv(4096)
            assert process.wait(timeout=5) == 0
        logs = process.stderr.read()
        assert "level=INFO" not in logs and "level=DEBUG" not in logs, logs
        assert "level=WARN" in logs and "level=ERROR" in logs, logs
        assert "status=503" in logs and "failed=inbound-concurrency" in logs, logs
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

    invalid = subprocess.run([isolated], env={"LOG_REDACT": "typo"}, capture_output=True, timeout=3)
    assert invalid.returncode and b"LOG_REDACT" in invalid.stderr

    for mode in ("module", "hono"):
        tcp = port()
        url = f"http://127.0.0.1:{tcp}"
        with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "ARGUMENT_MODE": mode,
                            "QWEATHER_HOST": "private.example"}) as process:
            assert ready(url + "/") == "200 1.1"
            for page in ["/", "/index.md"]:
                page_body = subprocess.check_output([curl, "-fsS", "--noproxy", "*", "--max-time", "3", url + page])
                assert b"private.example" not in page_body
            alerts = url + "/api/v1/weatherAlerts?ids="
            assert request(alerts + "private-id&API.QWeather.Host=private.example").stdout == "200 1.1"
            assert request(alerts + "32.125,119.5", "-H", "$argument: API.QWeather.Host=https://private.example").stdout == "200 1.1"
            process.terminate()
            assert process.wait(timeout=5) == 0
            logs = process.stderr.read()
        reason = "invalid-host" if mode == "module" else "host-not-allowed"
        assert logs.count("field=API.QWeather.Host") == 1, logs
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
    with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "HTTP2": "true",
                        "TLS_CERT_FILE": str(cert), "TLS_KEY_FILE": str(key)}):
        assert ready(tls_url, "--http2", "--cacert", str(cert)) == "200 2"
        assert request(tls_url, "--http1.1", "--cacert", str(cert)).stdout == "200 1.1"
        module = subprocess.check_output([
            curl, "--fail", "--silent", "--show-error", "--noproxy", "*", "--max-time", "3",
            "--http2", "--cacert", str(cert), tls_url + "modules/WeatherKit.sgmodule",
        ], text=True)
        assert tls_url + "api/v3/weather/" in module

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
    print("Isolated release verified log levels, redaction, settings diagnostics, HTTP/1.1, TLS HTTP/2, UDS, chunked limits, admission, SIGINT and SIGTERM")
