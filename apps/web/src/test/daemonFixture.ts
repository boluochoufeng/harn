import type { DaemonIdentity } from "@/generated/protocol";

export const testDaemon: DaemonIdentity = {
  instance_id: "dmon_mock",
  pid: 123,
  version: "0.1.0",
  host_arch: "x86_64",
  host_os: "linux",
  data_dir: "/home/dev/.harn",
  socket_path: "/home/dev/.harn/run/harnd.sock",
  executable_path: "/usr/bin/harnd",
  ws_listen: null,
  launch_origin: "manual",
  logging: { kind: "stderr" },
};
