import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AppInitState,
  AppSettings,
  ConnectionStatus,
  PortInfo,
} from "./types";
import "./App.css";

const BAUD_RATES = [1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200];
const DATA_BITS = [5, 6, 7, 8];
const PARITIES = ["none", "even", "odd", "mark", "space"];
const STOP_BITS = [1, 1.5, 2];
const ENCODINGS = ["utf8", "ascii"];
const POST_SCAN_KEYS = [
  { value: "enter", label: "Enter" },
  { value: "tab", label: "Tab" },
  { value: "none", label: "Chỉ dán (Không bấm)" },
];
const DEDUPLICATE_OPTIONS = [
  { value: 0, label: "Tắt (0s)" },
  { value: 1, label: "1 giây" },
  { value: 2, label: "2 giây" },
  { value: 3, label: "3 giây" },
  { value: 5, label: "5 giây" },
];

const DEFAULT_SETTINGS: AppSettings = {
  Port: "",
  VendorId: "",
  ProductId: "",
  DeviceName: "",
  BaudRate: 9600,
  DataBits: 8,
  Parity: "none",
  StopBits: 1,
  Encoding: "utf8",
  StartWithWindows: false,
  AutoReconnect: true,
  ReconnectIntervalSeconds: 5,
  AutoPaste: true,
  PostScanKey: "enter",
  PasteDelayMs: 150,
  EnterDelayMs: 250,
  RestoreClipboard: false,
  DeduplicateSeconds: 0,
  FilterScalePorts: true,
  ExcludedPorts: [],
};

function App() {
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [ports, setPorts] = useState<PortInfo[]>([]);
  const [status, setStatus] = useState<ConnectionStatus>({
    connected: false,
    message: "Đang kết nối...",
  });
  const [isAdmin, setIsAdmin] = useState(false);
  const [lastScan, setLastScan] = useState<string | null>(null);
  const [copiedLastScan, setCopiedLastScan] = useState(false);
  const [probingScale, setProbingScale] = useState(false);
  const [initialized, setInitialized] = useState(false);

  useEffect(() => {
    let mounted = true;
    const unlisteners: Array<() => void> = [];

    async function bootstrap() {
      unlisteners.push(
        await listen<ConnectionStatus>("status-changed", (event) => {
          if (mounted) setStatus(event.payload);
        })
      );

      unlisteners.push(
        await listen<PortInfo[]>("ports-updated", (event) => {
          if (mounted) setPorts(event.payload);
        })
      );

      unlisteners.push(
        await listen<AppSettings>("settings-updated", (event) => {
          if (mounted) setSettings(event.payload);
        })
      );

      unlisteners.push(
        await listen<string>("scan-received", (event) => {
          if (mounted) {
            setLastScan(event.payload);
            setCopiedLastScan(false);
          }
        })
      );

      try {
        const init = await invoke<AppInitState>("get_init_state");
        if (!mounted) return;
        setSettings(init.settings);
        setPorts(init.ports);
        setStatus(init.status);
        setIsAdmin(init.isAdmin);
        setLastScan(init.lastScan);
        setInitialized(true);
      } catch (err) {
        if (mounted) {
          setStatus({
            connected: false,
            message: `Không thể tải trạng thái: ${String(err)}`,
          });
        }
      }
    }

    bootstrap();

    return () => {
      mounted = false;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, []);

  async function saveAndConnect(next: AppSettings) {
    setSettings(next);
    if (!initialized) return;

    try {
      const updated = await invoke<AppSettings>("apply_settings", {
        payload: {
          port: next.Port,
          baudRate: next.BaudRate,
          dataBits: next.DataBits,
          parity: next.Parity,
          stopBits: next.StopBits,
          encoding: next.Encoding,
          startWithWindows: next.StartWithWindows,
          autoPaste: next.AutoPaste,
          postScanKey: next.PostScanKey,
          pasteDelayMs: next.PasteDelayMs,
          enterDelayMs: next.EnterDelayMs,
          restoreClipboard: next.RestoreClipboard,
          deduplicateSeconds: next.DeduplicateSeconds,
          filterScalePorts: next.FilterScalePorts,
        },
      });
      setSettings(updated);
    } catch (err) {
      console.error("apply_settings error", err);
    }
  }

  async function handleProbeScalePorts() {
    setProbingScale(true);
    try {
      const updated = await invoke<PortInfo[]>("probe_scale_ports");
      setPorts(updated);
    } catch (err) {
      console.error("probe_scale_ports error", err);
    } finally {
      setProbingScale(false);
    }
  }

  async function handleTogglePortExcluded(portPath: string, excluded: boolean) {
    try {
      const updated = await invoke<AppSettings>("set_port_excluded", {
        port: portPath,
        excluded,
      });
      setSettings(updated);
      const list = await invoke<PortInfo[]>("refresh_ports");
      setPorts(list);
    } catch (err) {
      console.error("set_port_excluded error", err);
    }
  }

  async function handleRefreshPortsOnFocus() {
    try {
      const list = await invoke<PortInfo[]>("refresh_ports");
      setPorts(list);
    } catch {
      // ignore transient enumeration error
    }
  }

  async function handleToggleConnection() {
    try {
      if (status.connected) {
        await invoke("disconnect_port");
      } else {
        await invoke("reconnect_port");
      }
    } catch (err) {
      console.error("toggle_connection error", err);
    }
  }

  async function handleCopyLastScan() {
    try {
      const ok = await invoke<boolean>("copy_last_scan");
      if (ok) {
        setCopiedLastScan(true);
        setTimeout(() => setCopiedLastScan(false), 1500);
      }
    } catch (err) {
      console.error("copy_last_scan error", err);
    }
  }

  const visiblePorts = settings.FilterScalePorts
    ? ports.filter((p) => !p.isScale)
    : ports;

  const excludedPortNames = Array.from(
    new Set([
      ...ports.filter((p) => p.isScale).map((p) => p.path),
      ...(settings.FilterScalePorts ? settings.ExcludedPorts : []),
    ])
  );

  const selectedPortExists =
    settings.Port === "" ||
    visiblePorts.some(
      (p) => p.path.toLowerCase() === settings.Port.toLowerCase()
    );

  return (
    <div className="app-root">
      {/* Card 1: Status & Quick Connect */}
      <section className="card">
        <div className="port-row">
          <label className="port-label" htmlFor="com-port">
            Cổng kết nối:
          </label>
          <select
            id="com-port"
            className="modern-select flex-1"
            value={settings.Port}
            title="Chọn cổng COM của thiết bị đọc CCCD"
            onFocus={handleRefreshPortsOnFocus}
            onChange={(e) =>
              saveAndConnect({ ...settings, Port: e.target.value })
            }
          >
            <option value="">-- Chọn cổng kết nối --</option>
            {!selectedPortExists && settings.Port && (
              <option value={settings.Port}>
                {settings.DeviceName
                  ? `${settings.Port} (${settings.DeviceName})`
                  : settings.Port}
              </option>
            )}
            {visiblePorts.map((p) => (
              <option key={p.path} value={p.path}>
                {p.displayName}
              </option>
            ))}
          </select>
          <button
            type="button"
            className="modern-btn btn-probe"
            disabled={probingScale}
            title="Tự động kiểm tra và loại bỏ cổng cân điện tử"
            onClick={handleProbeScalePorts}
          >
            {probingScale ? "Đang lọc..." : "Lọc cân"}
          </button>
          <button
            type="button"
            className={`modern-btn ${status.connected ? "btn-disconnect" : "btn-connect"}`}
            disabled={!status.connected && settings.Port === ""}
            onClick={handleToggleConnection}
          >
            {status.connected ? "Ngắt" : "Kết nối"}
          </button>
        </div>

        <div className="status-row">
          <span
            className={`status-dot ${status.connected ? "connected" : "disconnected"}`}
          />
          <span className="status-msg" title={status.message}>
            {status.message}
          </span>
          {isAdmin && <span className="admin-badge">(Admin)</span>}
          {settings.Port && (
            <button
              type="button"
              tabIndex={-1}
              className="btn-mark-scale"
              title={`Đánh dấu ${settings.Port} là cổng cân để ẩn và chuyển sang cổng khác`}
              onClick={(e) => {
                e.currentTarget.blur();
                handleTogglePortExcluded(settings.Port, true);
              }}
            >
              Ẩn cổng cân
            </button>
          )}
          {!settings.AutoPaste && (
            <span className="paused-badge">Tạm dừng dán</span>
          )}
        </div>

        {excludedPortNames.length > 0 && (
          <div className="excluded-row">
            <span className="excluded-label">Đã lọc cổng cân:</span>
            <div className="excluded-chips">
              {excludedPortNames.map((portName) => (
                <button
                  key={portName}
                  type="button"
                  className="scale-chip"
                  title={`Bấm để bỏ lọc ${portName}`}
                  onClick={() => handleTogglePortExcluded(portName, false)}
                >
                  {portName} ×
                </button>
              ))}
            </div>
          </div>
        )}
      </section>

      {/* Card 2: Serial & Scan Configuration */}
      <section className="card">
        <div className="config-grid">
          <div className="field">
            <label className="field-label" htmlFor="baud-rate">
              Baud Rate:
            </label>
            <select
              id="baud-rate"
              className="modern-select flex-1"
              value={settings.BaudRate}
              onChange={(e) =>
                saveAndConnect({ ...settings, BaudRate: Number(e.target.value) })
              }
            >
              {BAUD_RATES.map((br) => (
                <option key={br} value={br}>
                  {br}
                </option>
              ))}
            </select>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="data-bits">
              Data Bits:
            </label>
            <select
              id="data-bits"
              className="modern-select flex-1"
              value={settings.DataBits}
              onChange={(e) =>
                saveAndConnect({ ...settings, DataBits: Number(e.target.value) })
              }
            >
              {DATA_BITS.map((db) => (
                <option key={db} value={db}>
                  {db}
                </option>
              ))}
            </select>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="parity">
              Parity:
            </label>
            <select
              id="parity"
              className="modern-select flex-1"
              value={settings.Parity.toLowerCase()}
              onChange={(e) =>
                saveAndConnect({ ...settings, Parity: e.target.value })
              }
            >
              {PARITIES.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="stop-bits">
              Stop Bits:
            </label>
            <select
              id="stop-bits"
              className="modern-select flex-1"
              value={settings.StopBits}
              onChange={(e) =>
                saveAndConnect({ ...settings, StopBits: Number(e.target.value) })
              }
            >
              {STOP_BITS.map((sb) => (
                <option key={sb} value={sb}>
                  {sb}
                </option>
              ))}
            </select>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="encoding">
              Encoding:
            </label>
            <select
              id="encoding"
              className="modern-select flex-1"
              value={settings.Encoding.toLowerCase()}
              onChange={(e) =>
                saveAndConnect({ ...settings, Encoding: e.target.value })
              }
            >
              {ENCODINGS.map((enc) => (
                <option key={enc} value={enc}>
                  {enc}
                </option>
              ))}
            </select>
          </div>

          <label className="checkbox-field" htmlFor="auto-start">
            <input
              id="auto-start"
              type="checkbox"
              checked={settings.StartWithWindows}
              onChange={(e) =>
                saveAndConnect({
                  ...settings,
                  StartWithWindows: e.target.checked,
                })
              }
            />
            <span>Khởi động cùng Windows</span>
          </label>
        </div>

        <div className="section-divider" />

        <div className="config-grid">
          <div className="field">
            <label className="field-label" htmlFor="post-scan-key">
              Sau quét:
            </label>
            <select
              id="post-scan-key"
              className="modern-select flex-1"
              value={settings.PostScanKey.toLowerCase()}
              onChange={(e) =>
                saveAndConnect({ ...settings, PostScanKey: e.target.value })
              }
            >
              {POST_SCAN_KEYS.map((item) => (
                <option key={item.value} value={item.value}>
                  {item.label}
                </option>
              ))}
            </select>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="dedup-secs">
              Chống trùng:
            </label>
            <select
              id="dedup-secs"
              className="modern-select flex-1"
              value={settings.DeduplicateSeconds}
              onChange={(e) =>
                saveAndConnect({
                  ...settings,
                  DeduplicateSeconds: Number(e.target.value),
                })
              }
            >
              {DEDUPLICATE_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </div>

          <label className="checkbox-field" htmlFor="auto-paste">
            <input
              id="auto-paste"
              type="checkbox"
              checked={settings.AutoPaste}
              onChange={(e) =>
                saveAndConnect({
                  ...settings,
                  AutoPaste: e.target.checked,
                })
              }
            />
            <span>Tự động dán (Ctrl+V)</span>
          </label>

          <label
            className="checkbox-field"
            htmlFor="restore-clipboard"
            title="Khôi phục nội dung Clipboard trước đó sau khi dán xong"
          >
            <input
              id="restore-clipboard"
              type="checkbox"
              checked={settings.RestoreClipboard}
              onChange={(e) =>
                saveAndConnect({
                  ...settings,
                  RestoreClipboard: e.target.checked,
                })
              }
            />
            <span>Khôi phục Clipboard</span>
          </label>

          <label
            className="checkbox-field"
            htmlFor="filter-scale-ports"
            title="Tự động phát hiện, chặn dán nhầm và loại bỏ cổng cân điện tử"
          >
            <input
              id="filter-scale-ports"
              type="checkbox"
              checked={settings.FilterScalePorts}
              onChange={(e) =>
                saveAndConnect({
                  ...settings,
                  FilterScalePorts: e.target.checked,
                })
              }
            />
            <span>Lọc cổng cân thông minh</span>
          </label>
        </div>
      </section>

      {/* Last Scan Bar */}
      <section className="card last-scan-card">
        <span className="last-scan-label">Quét gần nhất:</span>
        <span
          className={`last-scan-value ${lastScan ? "" : "empty"}`}
          title={lastScan ?? ""}
        >
          {lastScan ?? "Chưa có dữ liệu"}
        </span>
        <button
          type="button"
          className="modern-btn btn-copy"
          disabled={!lastScan}
          onClick={handleCopyLastScan}
        >
          {copiedLastScan ? "Đã copy" : "Copy"}
        </button>
      </section>
    </div>
  );
}

export default App;
