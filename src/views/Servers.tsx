// Servers (#71): machines agents can run on or reach, per namespace. The core connects over SSH
// with a login kept in the vault, pins each server's host key, and checks every few minutes.

import { useEffect, useMemo, useState } from "react";
import { Download, MoreHorizontal, Pencil, Plus, RefreshCw, ShieldCheck, Trash2 } from "lucide-react";
import { Layout, LayoutContent, LayoutFooter, LayoutHeader, HStack, VStack, StackItem } from "@astryxdesign/core/Layout";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Icon } from "@astryxdesign/core/Icon";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { Token } from "@astryxdesign/core/Token";
import { Banner } from "@astryxdesign/core/Banner";
import { DropdownMenu } from "@astryxdesign/core/DropdownMenu";
import { AlertDialog } from "@astryxdesign/core/AlertDialog";
import { Dialog, DialogHeader } from "@astryxdesign/core/Dialog";
import { TextInput } from "@astryxdesign/core/TextInput";
import { TextArea } from "@astryxdesign/core/TextArea";
import { Selector } from "@astryxdesign/core/Selector";
import { CheckboxInput } from "@astryxdesign/core/CheckboxInput";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { EmptyState } from "@astryxdesign/core/EmptyState";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { VisuallyHidden } from "@astryxdesign/core/VisuallyHidden";
import { useStore, useToast } from "../store";
import { api, errorMessage, isLive, onServersChanged } from "../backend";
import type { Server } from "../bindings/Server";
import type { ServerInput } from "../bindings/ServerInput";
import type { Found } from "../bindings/Found";

const STATUS: Record<string, { label: string; dot: "success" | "warning" | "error" | "neutral" }> = {
  up: { label: "Reachable", dot: "success" },
  down: { label: "Unreachable", dot: "error" },
  unknown: { label: "Not checked yet", dot: "neutral" },
  host_key_changed: { label: "Host key changed", dot: "warning" },
};

/** Sample servers for the browser preview, where there is no core to connect with. */
function samples(ns: string): Server[] {
  const base = { ns, port: 22, auth: "key", via: null, notes: "", reason: "", checked_at: "just now", created_at: "", host_key: "SHA256:sample" };
  return [
    { ...base, id: "s1", name: "gpu-1", host: "10.20.0.11", user: "ubuntu", tags: ["gpu", "eu-west"], status: "up", latency_ms: 18, os: "Ubuntu 24.04.1 LTS", arch: "x86_64", engines: ["docker"] },
    { ...base, id: "s2", name: "bastion", host: "203.0.113.7", user: "admin", tags: ["prod"], status: "up", latency_ms: 42, os: "Debian GNU/Linux 13 (trixie)", arch: "aarch64", engines: [] },
    { ...base, id: "s3", name: "db-1", host: "10.20.0.30", user: "deploy", via: "s2", tags: ["prod"], status: "down", reason: "db-1 didn't answer within 10s", latency_ms: null, os: "", arch: "", engines: [] },
  ];
}

/** The namespace's servers: from the core, kept current by the heartbeat; samples in the preview. */
function useServers() {
  const { state } = useStore();
  const live = isLive();
  const [servers, setServers] = useState<Server[]>(() => (live ? [] : samples(state.ns)));
  const reload = () => {
    if (live) api.serverList(state.ns).then(setServers).catch(() => {});
  };
  useEffect(() => {
    if (!live) {
      setServers(samples(state.ns));
      return;
    }
    reload();
    const off = onServersChanged((ns) => {
      if (ns === state.ns) reload();
    });
    return () => {
      void off.then((f) => f());
    };
  }, [state.ns, live]);
  return { servers, setServers, reload, live };
}

const address = (s: Server) => `${s.user}@${s.host}${s.port === 22 ? "" : `:${s.port}`}`;

export function Servers() {
  const { state } = useStore();
  const toast = useToast();
  const { servers, setServers, reload, live } = useServers();
  const [editing, setEditing] = useState<Server | "new" | null>(null);
  const [importing, setImporting] = useState<Found[] | null>(null);
  const [removing, setRemoving] = useState<Server | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const byId = useMemo(() => new Map(servers.map((s) => [s.id, s])), [servers]);
  const changedKeys = servers.filter((s) => s.status === "host_key_changed");

  const replace = (s: Server) => setServers((list) => list.map((x) => (x.id === s.id ? s : x)));
  const run = async (s: Server, what: string, f: () => Promise<Server>) => {
    if (!live) return toast("The browser preview has no core to connect with", "info");
    setBusy(s.id);
    try {
      const updated = await f();
      replace(updated);
      toast(updated.status === "up" ? `${s.name} is reachable` : `${s.name}: ${updated.reason || STATUS[updated.status]?.label}`, updated.status === "up" ? "ok" : "warn");
    } catch (e) {
      toast(`${what} failed: ${errorMessage(e)}`, "err");
    } finally {
      setBusy(null);
    }
  };

  const importFrom = async (from: "ssh" | "csv" | "ansible") => {
    if (!live) return toast("Importing needs the desktop app or kalypso-server", "info");
    try {
      if (from === "ssh") {
        const found = await api.serverImportSshConfig();
        if (!found.length) return toast("~/.ssh/config names no hosts", "info");
        setImporting(found);
      } else {
        const input = document.createElement("input");
        input.type = "file";
        // Ansible inventories are often a file called hosts, with no extension.
        if (from === "csv") input.accept = ".csv,text/csv";
        input.onchange = async () => {
          const file = input.files?.[0];
          if (!file) return;
          try {
            const text = await file.text();
            const found = from === "csv" ? await api.serverImportCsv(text) : await api.serverImportAnsible(text);
            if (!found.length) return toast(`${file.name} names no hosts`, "info");
            setImporting(found);
          } catch (e) {
            toast(errorMessage(e), "err");
          }
        };
        input.click();
      }
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };

  const columns: TableColumn<Server>[] = [
    {
      key: "name",
      header: "Name",
      width: proportional(1),
      renderCell: (s) => (
        <VStack gap={1}>
          <Text type="body" maxLines={1}>{s.name}</Text>
          {s.tags.length > 0 && (
            <HStack gap={1} wrap="wrap">
              {s.tags.map((t) => <Token key={t} label={t} size="sm" />)}
            </HStack>
          )}
        </VStack>
      ),
    },
    {
      key: "address",
      header: "Address",
      width: proportional(1),
      renderCell: (s) => (
        <VStack gap={1}>
          <Text type="code" maxLines={1}>{address(s)}</Text>
          {s.via && <Text type="supporting" color="secondary" maxLines={1}>through {byId.get(s.via)?.name ?? "a jump host"}</Text>}
        </VStack>
      ),
    },
    {
      key: "status",
      header: "Status",
      width: pixel(190),
      renderCell: (s) => {
        const st = STATUS[s.status] ?? STATUS.unknown;
        return (
          <HStack gap={2} vAlign="center">
            <StatusDot variant={st.dot} label={st.label} tooltip={s.reason || undefined} isPulsing={busy === s.id} />
            <Text type="body" maxLines={1}>{busy === s.id ? "Checking…" : st.label}</Text>
            {s.status === "up" && s.latency_ms != null && <Text type="supporting" color="secondary">{s.latency_ms} ms</Text>}
          </HStack>
        );
      },
    },
    {
      key: "system",
      header: "System",
      width: proportional(1),
      renderCell: (s) =>
        s.os ? (
          <VStack gap={1}>
            <Text type="body" maxLines={1}>{s.os}{s.arch ? ` · ${s.arch}` : ""}</Text>
            <Text type="supporting" color="secondary" maxLines={1}>
              {s.engines.length ? s.engines.map((e) => (e === "docker" ? "Docker" : "Podman")).join(", ") : "No container engine"}
            </Text>
          </VStack>
        ) : (
          <Text type="supporting" color="secondary">Known after the first check</Text>
        ),
    },
    {
      key: "actions",
      header: <VisuallyHidden>Actions</VisuallyHidden>,
      width: pixel(56),
      renderCell: (s) => (
        <DropdownMenu
          button={{ label: `Actions for ${s.name}`, variant: "ghost", size: "sm", icon: <Icon icon={MoreHorizontal} size="sm" />, isIconOnly: true }}
          hasChevron={false}
          alignment="end"
          items={[
            { label: "Check now", icon: RefreshCw, onClick: () => void run(s, "Checking", () => api.serverCheck(state.ns, s.id)) },
            { label: "Edit", icon: Pencil, onClick: () => setEditing(s) },
            ...(s.status === "host_key_changed"
              ? [{ label: "Trust the new host key", icon: ShieldCheck, onClick: () => void run(s, "Trusting the key", () => api.serverTrustKey(state.ns, s.id)) }]
              : []),
            { label: "Remove", icon: Trash2, variant: "destructive" as const, onClick: () => setRemoving(s) },
          ]}
        />
      ),
    },
  ];

  return (
    <>
      <Layout
        height="fill"
        header={
          <LayoutHeader hasDivider padding={4}>
            <VStack gap={3}>
              <HStack wrap="wrap" gap={3} vAlign="center">
                <StackItem size="fill">
                  <VStack gap={1}>
                    <Heading level={1}>Servers</Heading>
                    <Text type="supporting" color="secondary">
                      Machines agents can run on or reach. KALYPSO connects over SSH, keeps each login in the vault, and checks every few minutes.
                    </Text>
                  </VStack>
                </StackItem>
                <DropdownMenu
                  button={{ label: "Import", variant: "secondary", icon: <Icon icon={Download} /> }}
                  items={[
                    { label: "From ~/.ssh/config", onClick: () => void importFrom("ssh") },
                    { label: "From a CSV file", onClick: () => void importFrom("csv") },
                    { label: "From an Ansible inventory", onClick: () => void importFrom("ansible") },
                  ]}
                />
                <Button label="Add server" variant="primary" icon={<Icon icon={Plus} />} onClick={() => setEditing("new")} />
              </HStack>
              {changedKeys.map((s) => (
                <Banner
                  key={s.id}
                  status="warning"
                  title={`${s.name} showed a different host key`}
                  description="KALYPSO stopped connecting to it. If the machine was reinstalled, trust its new key; if not, something may be pretending to be it."
                  endContent={<Button label="Trust the new key" variant="secondary" size="sm" onClick={() => void run(s, "Trusting the key", () => api.serverTrustKey(state.ns, s.id))} />}
                  collapsible={false}
                />
              ))}
            </VStack>
          </LayoutHeader>
        }
        content={
          <LayoutContent role="main" padding={0}>
            {servers.length === 0 ? (
              <EmptyState
                title="No servers yet"
                description="Add a VM, cloud instance or homelab box with an SSH key or password, or import them from ~/.ssh/config."
                actions={<Button label="Add server" variant="primary" onClick={() => setEditing("new")} />}
              />
            ) : (
              <Table<Server> data={servers} columns={columns} idKey="id" density="balanced" dividers="rows" textOverflow="truncate" hasHover />
            )}
          </LayoutContent>
        }
      />
      {editing && (
        <ServerForm
          server={editing === "new" ? null : editing}
          servers={servers}
          onClose={() => setEditing(null)}
          onSaved={(s) => {
            setEditing(null);
            if (live) reload();
            else setServers((list) => (list.some((x) => x.id === s.id) ? list.map((x) => (x.id === s.id ? s : x)) : [...list, s]));
            toast(s.status === "up" ? `${s.name} is reachable` : `${s.name} saved${s.reason ? `: ${s.reason}` : ""}`, s.status === "up" ? "ok" : "warn");
          }}
        />
      )}
      {importing && <ImportDialog found={importing} existing={servers} onClose={() => setImporting(null)} onDone={() => { setImporting(null); reload(); }} />}
      <AlertDialog
        isOpen={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null); }}
        title={`Remove ${removing?.name ?? "server"}?`}
        description="Its login is deleted from the vault. Servers reached through it lose their jump host."
        actionLabel="Remove"
        onAction={async () => {
          const s = removing;
          setRemoving(null);
          if (!s) return;
          if (live) {
            try {
              await api.serverDelete(state.ns, s.id);
            } catch (e) {
              return toast(errorMessage(e), "err");
            }
          }
          setServers((list) => list.filter((x) => x.id !== s.id));
          toast(`${s.name} removed`, "ok");
        }}
      />
    </>
  );
}

const splitTags = (t: string) => t.split(/[\s,]+/).map((x) => x.trim()).filter(Boolean);

function ServerForm({ server, servers, onClose, onSaved }: { server: Server | null; servers: Server[]; onClose: () => void; onSaved: (s: Server) => void }) {
  const { state } = useStore();
  const [f, setF] = useState({
    name: server?.name ?? "",
    host: server?.host ?? "",
    port: String(server?.port ?? 22),
    user: server?.user ?? "",
    auth: server?.auth ?? "key",
    secret: "",
    via: server?.via ?? "",
    tags: server?.tags.join(" ") ?? "",
    notes: server?.notes ?? "",
  });
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const set = (k: keyof typeof f) => (v: string) => setF((x) => ({ ...x, [k]: v }));
  const jumpHosts = servers.filter((s) => s.id !== server?.id);

  const save = async () => {
    const port = Number(f.port);
    if (!Number.isInteger(port) || port < 1 || port > 65535) return setError("The port is a number from 1 to 65535");
    const input: ServerInput = {
      id: server?.id,
      name: f.name,
      host: f.host,
      port,
      user: f.user,
      auth: f.auth,
      secret: f.secret || undefined,
      via: f.via || undefined,
      tags: splitTags(f.tags),
      notes: f.notes,
    };
    if (!isLive()) {
      onSaved({ ...(server ?? samples(state.ns)[0]), ...input, id: server?.id ?? `s${Date.now()}`, port, via: input.via ?? null, status: "unknown", reason: "", tags: input.tags, os: server?.os ?? "", arch: server?.arch ?? "", engines: server?.engines ?? [] } as Server);
      return;
    }
    setSaving(true);
    setError("");
    try {
      onSaved(await api.serverSave(state.ns, input));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  };

  const keepHint = server ? "Leave empty to keep the one in the vault." : undefined;
  return (
    <Dialog isOpen onOpenChange={(open) => { if (!open) onClose(); }} purpose="form" width={560}>
      <Layout
        header={<DialogHeader title={server ? `Edit ${server.name}` : "Add server"} subtitle="KALYPSO connects over SSH. The login is kept in the vault and never reaches a sandbox." onOpenChange={() => onClose()} />}
        content={
          <LayoutContent>
            <VStack gap={4}>
              {error && <Banner status="error" title={error} collapsible={false} />}
              <HStack gap={3}>
                <StackItem size="fill"><TextInput label="Name" value={f.name} onChange={set("name")} placeholder="gpu-1" isRequired /></StackItem>
                <StackItem size="fill"><TextInput label="User" value={f.user} onChange={set("user")} placeholder="ubuntu" isRequired /></StackItem>
              </HStack>
              <HStack gap={3}>
                <StackItem size="fill"><TextInput label="Host" value={f.host} onChange={set("host")} placeholder="10.0.0.5 or vm.example.com" isRequired /></StackItem>
                <TextInput label="Port" value={f.port} onChange={set("port")} inputMode="numeric" width={96} />
              </HStack>
              <VStack gap={2}>
                <Text type="label">Login</Text>
                <SegmentedControl label="Login" value={f.auth} onChange={set("auth")}>
                  <SegmentedControlItem value="key" label="SSH key" />
                  <SegmentedControlItem value="password" label="Password" />
                </SegmentedControl>
              </VStack>
              {f.auth === "key" ? (
                <TextArea
                  label="Private key"
                  value={f.secret}
                  onChange={set("secret")}
                  rows={4}
                  placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                  description={keepHint ?? "Paste the whole key file. Keys with a passphrase aren't supported yet: make one for KALYPSO."}
                />
              ) : (
                <TextInput label="Password" type="password" value={f.secret} onChange={set("secret")} description={keepHint} />
              )}
              {jumpHosts.length > 0 && (
                <Selector
                  label="Jump host"
                  description="Reach this server through another one."
                  options={[{ value: "", label: "None: connect directly" }, ...jumpHosts.map((s) => ({ value: s.id, label: s.name, description: address(s) }))]}
                  value={f.via}
                  onChange={(v) => set("via")(v ?? "")}
                  isOptional
                />
              )}
              <TextInput label="Tags" value={f.tags} onChange={set("tags")} placeholder="prod gpu eu-west" description="Separated by spaces. Rules and placement can target them." isOptional />
              <TextArea label="Notes" value={f.notes} onChange={set("notes")} rows={2} isOptional />
            </VStack>
          </LayoutContent>
        }
        footer={
          <LayoutFooter>
            <HStack gap={2} hAlign="end">
              <Button label="Cancel" variant="secondary" onClick={onClose} />
              <Button label={saving ? "Connecting…" : server ? "Save" : "Add and check"} variant="primary" isDisabled={saving} onClick={() => void save()} />
            </HStack>
          </LayoutFooter>
        }
      />
    </Dialog>
  );
}

/** Pick servers found in ~/.ssh/config, a CSV or an Ansible inventory and add them, with their key files or one shared key. */
function ImportDialog({ found, existing, onClose, onDone }: { found: Found[]; existing: Server[]; onClose: () => void; onDone: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const taken = new Set(existing.map((s) => s.name));
  const [picked, setPicked] = useState<Set<string>>(() => new Set(found.filter((f) => !taken.has(f.name) && f.user).map((f) => f.name)));
  const allHaveFiles = found.filter((f) => picked.has(f.name)).every((f) => f.identity_file);
  const [source, setSource] = useState(allHaveFiles ? "files" : "paste");
  const [key, setKey] = useState("");
  const [user, setUser] = useState("");
  const [saving, setSaving] = useState(false);

  const toggle = (name: string, on: boolean) => setPicked((p) => { const n = new Set(p); if (on) n.add(name); else n.delete(name); return n; });

  const run = async () => {
    setSaving(true);
    const chosen = found.filter((f) => picked.has(f.name));
    // Jump hosts first, so the servers behind them can point at them.
    chosen.sort((a, b) => Number(!!a.via) - Number(!!b.via));
    const ids = new Map(existing.map((s) => [s.name, s.id]));
    const failed: string[] = [];
    for (const f of chosen) {
      try {
        const secret = source === "files" && f.identity_file ? await api.serverReadKey(f.identity_file) : key;
        const s = await api.serverSave(state.ns, {
          name: f.name, host: f.host, port: f.port, user: f.user || user, auth: "key", secret,
          via: f.via ? ids.get(f.via) : undefined, tags: f.tags, notes: "",
        });
        ids.set(s.name, s.id);
      } catch (e) {
        failed.push(`${f.name}: ${errorMessage(e)}`);
      }
    }
    setSaving(false);
    if (failed.length) toast(`Not imported: ${failed.join("; ")}`, "err");
    else toast(`Imported ${chosen.length} server${chosen.length === 1 ? "" : "s"}`, "ok");
    onDone();
  };

  const missingUser = found.some((f) => picked.has(f.name) && !f.user);
  return (
    <Dialog isOpen onOpenChange={(open) => { if (!open) onClose(); }} purpose="form" width={560}>
      <Layout
        header={<DialogHeader title="Import servers" subtitle="Pick the ones to add. Each is checked once it's added." onOpenChange={() => onClose()} />}
        content={
          <LayoutContent>
            <VStack gap={4}>
              <VStack gap={2}>
                {found.map((f) => (
                  <CheckboxInput
                    key={f.name}
                    label={f.name}
                    description={taken.has(f.name) ? "Already added" : `${f.user || "?"}@${f.host}${f.port === 22 ? "" : `:${f.port}`}${f.via ? ` through ${f.via}` : ""}`}
                    value={picked.has(f.name)}
                    onChange={(on) => toggle(f.name, on)}
                    isDisabled={taken.has(f.name)}
                  />
                ))}
              </VStack>
              {missingUser && <TextInput label="User" value={user} onChange={setUser} description="For the servers that don't name one." />}
              <VStack gap={2}>
                <Text type="label">Login</Text>
                <SegmentedControl label="Login" value={source} onChange={setSource}>
                  <SegmentedControlItem value="files" label="Their key files" isDisabled={!allHaveFiles} />
                  <SegmentedControlItem value="paste" label="One key for all" />
                </SegmentedControl>
                {source === "files" ? (
                  <Text type="supporting" color="secondary">Each server's IdentityFile is read from ~/.ssh and kept in the vault.</Text>
                ) : (
                  <TextArea label="Private key" value={key} onChange={setKey} rows={4} placeholder="-----BEGIN OPENSSH PRIVATE KEY-----" />
                )}
              </VStack>
            </VStack>
          </LayoutContent>
        }
        footer={
          <LayoutFooter>
            <HStack gap={2} hAlign="end">
              <Button label="Cancel" variant="secondary" onClick={onClose} />
              <Button
                label={saving ? "Importing…" : `Import ${picked.size}`}
                variant="primary"
                isDisabled={saving || picked.size === 0 || (source === "paste" && !key) || (missingUser && !user)}
                onClick={() => void run()}
              />
            </HStack>
          </LayoutFooter>
        }
      />
    </Dialog>
  );
}
