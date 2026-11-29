import React from "react";
import {
  Cpu,
  Database,
  GitBranch,
  Monitor,
  MonitorPlay,
  Network,
  Server,
  SquareTerminal,
  Smartphone,
  Terminal,
  TerminalSquare,
  Usb,
} from "lucide-react";
import type { DbConfig, ProtocolType } from "../types/domain";
import { DbEngineIcon } from "./DbEngineIcon";
import { dbEngineLabel } from "../utils/dbSession";

interface ProtocolBadgeProps {
  protocol: ProtocolType;
  size?: number;
  /** A database session's engine: its logo instead of the generic one. */
  db?: Pick<DbConfig, "engine" | "variant"> | null;
}

export const ProtocolBadge: React.FC<ProtocolBadgeProps> = ({
  protocol,
  size = 14,
  db,
}) => {
  switch (protocol) {
    case "rdp":
      return (
        <span className="proto-badge proto-rdp" title="RDP">
          <Monitor size={size} />
        </span>
      );
    case "vnc":
      return (
        <span className="proto-badge proto-vnc" title="VNC">
          <MonitorPlay size={size} />
        </span>
      );
    case "ssh":
      return (
        <span className="proto-badge proto-ssh" title="SSH2">
          <Server size={size} />
        </span>
      );
    case "powershell":
      return (
        <span className="proto-badge proto-ps" title="PowerShell">
          <Terminal size={size} />
        </span>
      );
    case "cmd":
      return (
        <span className="proto-badge proto-cmd" title="Command Prompt">
          <SquareTerminal size={size} />
        </span>
      );
    case "gitbash":
      return (
        <span className="proto-badge proto-gitbash" title="Git Bash">
          <GitBranch size={size} />
        </span>
      );
    case "wsl":
      return (
        <span className="proto-badge proto-wsl" title="WSL Linux">
          <Cpu size={size} />
        </span>
      );
    case "tcp":
      return (
        <span className="proto-badge proto-tcp" title="Raw TCP">
          <Network size={size} />
        </span>
      );
    case "telnet":
      return (
        <span className="proto-badge proto-telnet" title="Telnet">
          <TerminalSquare size={size} />
        </span>
      );
    case "serial":
      return (
        <span className="proto-badge proto-serial" title="Serial">
          <Usb size={size} />
        </span>
      );
    case "database":
      return (
        <span className="proto-badge proto-database" title={db ? dbEngineLabel(db) : "Database"}>
          {db ? <DbEngineIcon db={db} size={size} /> : <Database size={size} />}
        </span>
      );
    case "adb":
      return (
        <span className="proto-badge proto-adb" title="ADB">
          <Smartphone size={size} />
        </span>
      );
    default:
      return (
        <span className="proto-badge proto-custom" title="Custom Shell">
          <Terminal size={size} />
        </span>
      );
  }
};
