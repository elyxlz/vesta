import asyncio
import stat
import sys

from vesta_browser import display, doctor
from vesta_browser import protocol as p
from vesta_browser.runtime_paths import load_paths

from .fakes import write_display_fakes, write_fakes
from .hermetic import isolated_path
from .waiting import request, wait_until_dead, with_daemon


def test_doctor_reports_daemon_engines_sessions_and_disk(tmp_path, monkeypatch):
    bin_dir = isolated_path(tmp_path, monkeypatch)
    env = write_fakes(bin_dir)
    write_display_fakes(bin_dir, tmp_path / "x11")
    env["VESTA_BROWSER_CAMOUFOX_PYTHON"] = sys.executable
    paths = load_paths(env, tmp_path)

    data = _doctor(paths)["data"]
    assert data["daemon"]["protocol_version"] == 1 and data["daemon"]["socket"] == str(paths.socket)
    assert data["engines"]["display"]["ready"] is True and data["engines"]["display"]["missing"] == []
    assert data["engines"]["routes"]["standard"]["ready"] is True
    assert data["engines"]["routes"]["stealth"]["ready"] is False
    assert data["engines"]["versions"]["camoufox"] == "unavailable"  # the test interpreter has no camoufox
    assert data["sessions"] == [] and data["artifacts"]["bytes"] == 0 and data["last_error"] is None


def test_doctor_kills_a_hung_version_probe(tmp_path, monkeypatch):
    env = write_fakes(tmp_path / "bin")
    env["VESTA_BROWSER_CAMOUFOX_PYTHON"] = sys.executable
    pid_file = tmp_path / "chromium.pid"
    hang_script = tmp_path / "bin" / "hang-chromium"
    hang_script.write_text(
        f"#!{sys.executable}\nimport os, pathlib, time\npathlib.Path({str(pid_file)!r}).write_text(str(os.getpid()))\ntime.sleep(30)\n"
    )
    hang_script.chmod(hang_script.stat().st_mode | stat.S_IEXEC)
    env["VESTA_BROWSER_CHROMIUM"] = str(hang_script)
    monkeypatch.setattr(doctor, "VERSION_PROBE_TIMEOUT_SECS", 0.5)
    paths = load_paths(env, tmp_path)

    data = asyncio.run(doctor.versions(paths))
    assert data["chromium"] == "unavailable"

    assert asyncio.run(wait_until_dead(int(pid_file.read_text()), 2)) is True


def _doctor(paths):
    async def run():
        return await request(paths, p.request("doctor", "d"))

    return with_daemon(paths, run)


def test_doctor_reports_a_ready_handover_and_no_live_handover(tmp_path, monkeypatch):
    bin_dir = isolated_path(tmp_path, monkeypatch)
    x11_dir = tmp_path / "x11"
    env = write_fakes(bin_dir)
    write_display_fakes(bin_dir, x11_dir)
    env["VESTA_BROWSER_CAMOUFOX_PYTHON"] = sys.executable
    novnc = tmp_path / "novnc" / "core"
    novnc.mkdir(parents=True)
    (novnc / "rfb.js").write_text("export default class RFB {}\n")
    env["VESTA_BROWSER_NOVNC_DIR"] = str(novnc.parent)
    env["VESTA_BROWSER_X11_DIR"] = str(x11_dir)
    paths = load_paths(env, tmp_path)
    monkeypatch.setenv("VESTAD_PUBLIC_URL", "https://box.example")
    monkeypatch.setenv("AGENT_NAME", "agent")

    data = _doctor(paths)["data"]
    assert data["handover"]["ready"] is True and data["handover"]["missing"] == []
    assert data["handover"]["state"] == "inactive" and "user_url" not in data["handover"]


def test_doctor_lists_every_missing_handover_binary_with_an_empty_path(tmp_path, monkeypatch):
    env = write_fakes(tmp_path / "bin")
    env["VESTA_BROWSER_CAMOUFOX_PYTHON"] = sys.executable
    env["VESTA_BROWSER_NOVNC_DIR"] = str(tmp_path / "no-novnc")
    monkeypatch.setenv("PATH", "")
    monkeypatch.setenv("VESTAD_PUBLIC_URL", "https://box.example")
    monkeypatch.setenv("AGENT_NAME", "agent")
    paths = load_paths(env, tmp_path)

    data = _doctor(paths)["data"]
    assert data["engines"]["display"]["ready"] is False
    assert sorted(data["engines"]["display"]["missing"]) == sorted(display.DISPLAY_BINARIES)
    assert data["engines"]["routes"]["standard"]["ready"] is False
    assert data["handover"]["ready"] is False
    assert sorted(data["handover"]["missing"]) == sorted([*display.STREAM_BINARIES, "novnc"])


def test_doctor_calls_the_handover_unready_without_a_public_url(tmp_path, monkeypatch):
    """A start refuses without VESTAD_PUBLIC_URL, so doctor must not report the handover ready."""
    bin_dir = isolated_path(tmp_path, monkeypatch)
    x11_dir = tmp_path / "x11"
    env = write_fakes(bin_dir)
    write_display_fakes(bin_dir, x11_dir)
    env["VESTA_BROWSER_CAMOUFOX_PYTHON"] = sys.executable
    novnc = tmp_path / "novnc" / "core"
    novnc.mkdir(parents=True)
    (novnc / "rfb.js").write_text("export default class RFB {}\n")
    env["VESTA_BROWSER_NOVNC_DIR"] = str(novnc.parent)
    env["VESTA_BROWSER_X11_DIR"] = str(x11_dir)
    paths = load_paths(env, tmp_path)
    monkeypatch.delenv("VESTAD_PUBLIC_URL", raising=False)
    monkeypatch.setenv("AGENT_NAME", "agent")

    data = _doctor(paths)["data"]
    assert data["handover"]["ready"] is False
    assert data["handover"]["missing"] == ["VESTAD_PUBLIC_URL"]
