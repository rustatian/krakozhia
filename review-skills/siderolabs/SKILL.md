---
name: siderolabs
description: Static review rules for Talos Linux and Omni configurations, scripts, and automation. Use when reviewing Talos or SideroLabs Omni files.
---

# Talos Linux and Omni Review Rules

- Flag SSH commands, SSH keys, SSH port exposure, or shell-session automation targeting Talos Linux nodes. Talos Linux has no SSH server.
- Flag scripts or configs that mutate `/etc` or `/var` directly on nodes, invoke package managers (`apt`, `yum`, `apk`, `pacman`), or run `kubeadm`. Talos is immutable and API-driven.
- Flag direct modifications to system certificates or systemd units on Talos nodes.
- Flag `talosctl bootstrap` placed inside retry loops or idempotency wrappers. Bootstrap must run only once per cluster.
- Flag manifests, patches, or scripts that bypass Omni reconciliation on Omni-managed clusters.
- Flag unguarded destructive commands (`talosctl reset`, `omnictl cluster delete`) in scripts or automation without explicit confirmation guards.
