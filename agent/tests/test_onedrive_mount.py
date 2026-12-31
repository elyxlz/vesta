"""The onedrive skill on a container that may not mount: it says so and names what works, before it touches the mount folder."""

import importlib.util
import pathlib as pl

import pytest

SCRIPT = pl.Path(__file__).resolve().parents[2] / "agent/skills/onedrive/scripts/onedrive_setup.py"
WITHOUT_SYS_ADMIN = "Name:\tpython3\nCapPrm:\t00000000a82425fb\nCapEff:\t00000000a80405fb\n"
WITH_SYS_ADMIN = "Name:\tpython3\nCapPrm:\t00000000a82425fb\nCapEff:\t00000000a82425fb\n"


@pytest.fixture
def onedrive():
    spec = importlib.util.spec_from_file_location("onedrive_setup", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_only_an_effective_sys_admin_can_mount(onedrive):
    assert onedrive._holds_mount_capability(WITH_SYS_ADMIN)
    assert not onedrive._holds_mount_capability(WITHOUT_SYS_ADMIN)


def test_a_mount_that_cannot_work_fails_with_the_alternative_and_changes_nothing(onedrive, monkeypatch, tmp_path, capsys):
    (tmp_path / "rclone.conf").write_text("[onedrive]\n")
    kept = tmp_path / "mount/kept"
    kept.parent.mkdir()
    kept.write_text("x")
    monkeypatch.setenv("ONEDRIVE_DATA_DIR", str(tmp_path))
    monkeypatch.setenv("ONEDRIVE_MOUNT_DIR", str(kept.parent))
    monkeypatch.setattr(onedrive, "_holds_mount_capability", lambda _status: False)

    with pytest.raises(SystemExit) as stopped:
        onedrive.mount()

    printed = capsys.readouterr()
    assert stopped.value.code == 1
    assert printed.out == ""
    assert "SYS_ADMIN" in printed.err and "rclone copy" in printed.err
    assert kept.exists()
