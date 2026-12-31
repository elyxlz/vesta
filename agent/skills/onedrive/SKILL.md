---
name: onedrive
description: OneDrive cloud files: access, mount, or manage via rclone.
---

# OneDrive

Access OneDrive files via rclone. The commands under Usage work on every agent. A mount at `~/onedrive` is a convenience on top, and only some agents can have one: it needs the `SYS_ADMIN` capability, which is fixed when the container is made and which an agent in guest mode does not have.

**Setup**: See [SETUP.md](SETUP.md)

**Mount, and mount again on restart**:

```bash
python3 ~/agent/skills/onedrive/scripts/onedrive_setup.py can-mount && rclone mount onedrive: ~/onedrive --daemon --vfs-cache-mode full
```

`can-mount` stops the command with the reason when this agent cannot mount. Then work with `rclone ls` and `rclone copy`, and leave the mount out of your startup commands.

## Usage

```bash
rclone ls onedrive:
rclone copy onedrive:Documents/file.pdf /tmp/
rclone copy /tmp/file.pdf onedrive:Documents/
rclone tree onedrive: --max-depth 2
```

## Notes
- Don't use `rclone config` or `rclone authorize`. Neither handles device code flow in a headless container
- Use tenant `common` not org tenant for personal accounts
- Keep scopes minimal (`Files.ReadWrite.All offline_access`). Extra scopes can cause the device code to fail with a misleading "expired" error
- Install `unzip` before rclone or the install script fails silently
- rclone refreshes tokens automatically once the initial config is set up

### File Organization
[How the user organizes their OneDrive files]
