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
        assert "[#" not in process.stderr.read()

    tcp = port()
    with run(isolated, {"HOST": "127.0.0.1", "PORT": str(tcp), "LOG_LEVEL": "DEBUG"}) as process:
        url = f"http://127.0.0.1:{tcp}"
        assert ready(url + "/") == "200 1.1"
        alert = url + "/api/v1/weatherAlerts?ids=private-id&API.QWeather.Token=private-query"
        assert request(alert, "-H", "Authorization: Bearer private-auth",
                       "-H", "Cookie: test=private-cookie",
                       "--data-binary", "private-body").stdout == "200 1.1"
        process.terminate()
        _, logs = process.communicate(timeout=5)
        assert "ℹ️ [#1] ☑️ Request POST /api/v1/weatherAlerts" in logs, logs
        assert "⚠️ [#1] GetWeatherAlerts missing or unsupported identifier" in logs, logs
        assert "🅱️ [#1] GetWeatherAlerts details=0" in logs, logs
        assert "ℹ️ [#1] ✅ Response /api/v1/weatherAlerts status=200" in logs, logs
        assert f"Request POST URL: {alert}" in logs
        assert 'Request header authorization: "Bearer private-auth"' in logs
        assert 'Request header cookie: "test=private-cookie"' in logs
        assert 'Request body: "private-body"' in logs
        assert 'Settings: ' in logs and '"Token":"private-query"' in logs
        assert 'Response header content-type: "application/json"' in logs
        assert 'Response body: "[]"' in logs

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
    print("Isolated release verified HTTP/1.1, TLS HTTP/2, UDS, chunked limits, admission, SIGINT and SIGTERM")
