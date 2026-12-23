-- Debug sandboxes: extra capabilities for eBPF, packet capture and ptrace, approved by the user.
ALTER TABLE sandboxes ADD COLUMN debug INTEGER NOT NULL DEFAULT 0;
