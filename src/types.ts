export interface AppSettings {
  Port: string;
  VendorId: string;
  ProductId: string;
  DeviceName: string;
  SerialNumber?: string;
  BaudRate: number;
  DataBits: number;
  Parity: string;
  StopBits: number;
  Encoding: string;
  StartWithWindows: boolean;
  AutoReconnect: boolean;
  ReconnectIntervalSeconds: number;
  AutoPaste: boolean;
  PostScanKey: string;
  PasteDelayMs: number;
  EnterDelayMs: number;
  RestoreClipboard: boolean;
  DeduplicateSeconds: number;
  FilterScalePorts: boolean;
  ExcludedPorts: string[];
}

export interface PortInfo {
  path: string;
  friendlyName: string;
  vendorId: string;
  productId: string;
  serialNumber?: string;
  displayName: string;
  isScale?: boolean;
}

export interface ConnectionStatus {
  connected: boolean;
  message: string;
}

export interface AppInitState {
  settings: AppSettings;
  ports: PortInfo[];
  status: ConnectionStatus;
  isAdmin: boolean;
  lastScan: string | null;
}
