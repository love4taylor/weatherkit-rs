#!/usr/bin/env python3
import contextlib
import json
import os
import pathlib
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

curl = shutil.which("curl")
assert curl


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
def run(path, server, sig=signal.SIGTERM, *, api=None, colocated=False):
    settings = {"Server": server}
    if api is not None:
        settings["Database"] = {"API": api}
    config = path.with_name("settings.json" if colocated else "custom.json")
    config.write_text(json.dumps(settings))
    args = [path] if colocated else [path, "--config", config]
    with subprocess.Popen(
        args, cwd=path.parent, env={"PATH": "/nonexistent", "PORT": "invalid"},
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


def verify(binary, directory):
    isolated = directory / "weatherkit"
    shutil.copy2(binary, isolated)
    for option in ["--help", "-h"]:
        help_text = subprocess.check_output([isolated, option], text=True)
        assert "--config" in help_text and "settings.json" in help_text
    version = subprocess.check_output([isolated, "--version"], text=True)
    assert re.fullmatch(r"weatherkit (?:[0-9a-f]{4,64}(?:-dirty)?|unknown)\n", version), version
    assert subprocess.check_output([isolated, "-V"], text=True) == version
    for args in [["--config"], ["--config="], ["--unknown"], ["-c", "one", "-c", "two"]]:
        error = subprocess.run([isolated, *args], capture_output=True, timeout=3)
        assert error.returncode == 2 and b"--help" in error.stderr
    missing = subprocess.run([isolated, "-c", directory / "missing.json"], capture_output=True, timeout=3)
    assert missing.returncode == 1 and b"missing.json" in missing.stderr

    tcp = port()
    with run(isolated, {"Port": tcp}, signal.SIGINT, colocated=True) as process:
        url = f"http://127.0.0.1:{tcp}"
        assert ready(url + "/", "--http1.1") == "200 1.1"
        if sys.platform.startswith("linux"):
            # A wildcard listener would also accept connections on this loopback address.
            with socket.socket() as probe:
                probe.settimeout(1)
                assert probe.connect_ex(("127.0.0.2", tcp)) != 0
        assert request(url + "/modules/../index.md", "--path-as-is").stdout == "404 1.1"
        alerts = url + "/api/v1/weatherAlerts?ids=&API.QWeather.Host[0]=private.example"
        assert request(alerts, "--globoff", "-H", "$argument: DataSets[128]=private-item").stdout == "200 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n")
            time.sleep(.05)
            assert request(url + "/").stdout == "200 1.1"
            assert request(url + "/", "--data-binary", "abc").stdout == "405 1.1"
            stream.sendall(b"5\r\n56789\r\n0\r\n\r\n")
            assert b" 405 " in stream.recv(1024)
        assert request(url + "/").stdout == "200 1.1"
        with socket.create_connection(("127.0.0.1", tcp), timeout=2) as stream:
            stream.sendall(b"POST /api/v1/weatherAlerts?ids= HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\n\r\n12")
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
        assert "level=WARN" in logs, logs
        assert "private-" not in logs and "private.example" not in logs and "client=" not in logs, logs
        assert "failed=settings" not in logs, logs

    for level, redact in [("OFF", False), ("ERROR", False), ("INFO", False),
                          ("DEBUG", None), ("DEBUG", False), ("ALL", True)]:
        tcp = port()
        settings = {"Port": tcp, "LogLevel": level}
        if redact is not None:
            settings["LogRedact"] = redact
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
        if level == "DEBUG" and redact is False:
            assert f'event=url stage=request url="{alert}"' in logs, logs
            assert 'name=authorization value="Bearer private-auth"' in logs, logs
            assert 'name=cookie value="test=private-cookie"' in logs, logs
            assert r'name=x-example value="\"private-quote\"\\path\tend"' in logs, logs
            assert 'data="private-body\\nsecond-line"' in logs, logs
            effective = next(line for line in logs.splitlines() if "event=settings data=" in line)
            assert "private-query" not in effective, effective
            assert 'stage=response name=content-type value="application/json"' in logs, logs
            assert 'event=body stage=response bytes=2 encoding=utf8 data="[]"' in logs, logs
        else:
            assert "private-" not in logs and "192.0.2.1" not in logs and " data=" not in logs, logs

    config = directory / "invalid.json"
    for name, value in [("LogRedact", "false"), ("ClientIPHeader", "typo"), ("LogLevel", "typo"),
                        ("Port", 65536), ("TrustedProxyIPs", ["typo"])]:
        config.write_text(json.dumps({"Server": {name: value}}))
        invalid = subprocess.run([isolated, f"--config={config}"], capture_output=True, timeout=3)
        assert invalid.returncode == 1 and b"Server" in invalid.stderr

    for options, trusted in [
        ({}, False),
        ({"TrustedProxyIPs": ["127.0.0.1"]}, True),
        ({"TrustedProxyIPs": ["192.0.2.1"]}, False),
        ({"TrustedProxyIPs": [], "ClientIPHeader": "cf-connecting-ip"}, False),
        ({"TrustedProxyIPs": ["127.0.0.1"], "ClientIPHeader": "cf-connecting-ip"}, True),
    ]:
        tcp = port()
        url = f"http://127.0.0.1:{tcp}/"
        with run(isolated, {"Port": tcp, **options}):
            ready(url)
            module = subprocess.check_output([
                curl, "-fsS", "--noproxy", "*", "--max-time", "3",
                "-H", "X-Forwarded-Host: weather.example", "-H", "X-Forwarded-Proto: https",
                url + "modules/WeatherKit.sgmodule",
            ], text=True)
            expected = "https://weather.example/" if trusted else url
            assert expected + "api/v3/weather/" in module

    tcp = port()
    url = f"http://127.0.0.1:{tcp}"
    with run(isolated, {"Port": tcp}, api={"QWeather": {"Host": "private.example"}}) as process:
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
    reason = "host-not-allowed"
    assert logs.count("field=API.QWeather.Host") == 1, logs
    assert f"event=provider target=QWeather.WeatherAlert field=API.QWeather.Host reason={reason}" in logs, logs
    assert "private.example" not in logs and "failed=settings" not in logs, logs

    tcp = port()
    with run(isolated, {"Port": tcp}, api={"QWeather": {"Host": "example.xy.qweatherapi.com"}}):
        assert ready(f"http://127.0.0.1:{tcp}/") == "200 1.1"

    tcp = port()
    url = f"http://127.0.0.1:{tcp}"
    with run(isolated, {"Port": tcp}):
        assert ready(url + "/") == "200 1.1"
        alerts = url + "/weatherkit.apple.com/api/v1/weatherAlerts?ids="
        for header in ["Host: alternate.example", "Origin: https://alternate.example", "Origin: https://weatherkit.apple.com"]:
            result = request(alerts, "-H", header)
            assert result.stdout == "200 1.1", result
        module = subprocess.check_output([
            curl, "-fsS", "--noproxy", "*", "--max-time", "3", url + "/modules/WeatherKit.sgmodule",
        ], text=True)
        assert url + "/api/v3/weather/" in module

    unix = directory / "weatherkit.sock"
    with socket.socket(socket.AF_UNIX) as stale:
        stale.bind(str(unix))
    with run(isolated, {"Host": "invalid", "SocketPath": str(unix)}):
        assert ready("http://localhost/", "--unix-socket", str(unix)) == "200 1.1"
        assert unix.stat().st_mode & 0o777 == 0o660
        module = subprocess.check_output([
            curl, "-fsS", "--unix-socket", str(unix), "--noproxy", "*", "--max-time", "3",
            "-H", "X-Forwarded-Host: weather.example", "-H", "X-Forwarded-Proto: https",
            "http://localhost/modules/WeatherKit.sgmodule",
        ], text=True)
        assert "https://weather.example/api/v3/weather/" in module
    assert not unix.exists()
    unix.write_text("preserve")
    failure = subprocess.run([isolated, "-c", directory / "custom.json"], cwd=directory, capture_output=True, timeout=3)
    assert failure.returncode and unix.read_text() == "preserve"
    print("Isolated release verified CLI, JSON settings, log levels, redaction, proxy trust, HTTP/1.1, "
          "UDS, chunked uploads, alert CORS, SIGINT and SIGTERM")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="weatherkit-release.") as tmp:
        verify(pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(tmp))
