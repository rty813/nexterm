import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "../i18n";
import { ServerMonitorPanel } from "../components/ServerMonitor";
import { MonitorVisible, useMonitorSnapshot } from "../hooks/useServerMonitor";
import { backend } from "../services/backend";

const { menu, confirm } = vi.hoisted(() => ({ menu: vi.fn(), confirm: vi.fn() }));
vi.mock("../components/ContextMenu", () => ({ useContextMenu: () => menu }));
vi.mock("../utils/confirm", () => ({ confirmAsk: confirm }));
vi.mock("../services/backend", () => ({
  isTauriRuntime: () => false,
  backend: {
    serverStatsStop: vi.fn(async () => undefined),
    serverStatsSample: vi.fn(async () => "@@unsupported test\n"),
    serverStatsProcesses: vi.fn(async (pane: string) => [
      "@@ps_mode procps", "22 1 test 1.0 0.1 200 S mysql-" + pane, "33 1 test 1.0 0.2 201 S node-" + pane, "@@end",
    ].join("\n")),
    serverStatsProcessAction: vi.fn(),
    serverStatsDocker: vi.fn(async () => "@@docker_status ok\n@@docker_version\n27\n@@end\n"),
    serverStatsDockerAction: vi.fn(),
    serverStatsCompose: vi.fn(async () => [
      "@@compose_status ok", "@@compose_bin docker compose", "@@compose_ls",
      '[{"Name":"demo","Status":"running(1)","ConfigFiles":"/srv/demo/compose.yml"}]',
      "@@compose_containers", "demo|web|demo-web|running|Up|nginx", "@@end",
    ].join("\n")),
    serverStatsComposeAction: vi.fn(),
  },
}));

const doc = Object.assign(new EventTarget(), { hidden: false });
let view: ReactTestRenderer;

beforeEach(() => {
  vi.clearAllMocks();
  vi.useFakeTimers();
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", globalThis);
  doc.hidden = false;
});
afterEach(async () => {
  await act(async () => { view?.unmount(); });
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it.each([0, 3000])("releases a manual refresh cancelled while hidden (interval %i)", async (interval) => {
  let finish!: (value: string) => void;
  const load = vi.fn(async () => "first").mockImplementationOnce(async () => "first")
    .mockImplementationOnce(() => new Promise<string>(resolve => { finish = resolve; }));
  function ManualPage() {
    // Hardware has no polling. A Docker view with no daemon also stops polling.
    const { loading, value, refresh } = useMonitorSnapshot("p", load, interval, { canPoll: () => false });
    return <button disabled={loading} onClick={() => void refresh()}>{value}</button>;
  }
  await act(async () => { view = create(<ManualPage />); });
  const button = () => view.root.findByType("button");
  await act(async () => { button().props.onClick(); });
  expect(button().props.disabled).toBe(true);
  await act(async () => {
    doc.hidden = true;
    doc.dispatchEvent(new Event("visibilitychange"));
    finish("cancelled");
  });
  await act(async () => {
    doc.hidden = false;
    doc.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(120_000);
  });
  expect(button().props.disabled).toBe(false);
  expect(button().children).toEqual(["first"]);
  expect(load).toHaveBeenCalledTimes(2);
  expect(backend.serverStatsStop).toHaveBeenCalledWith("p", false);
});

it.each(["unmounted", "panel hidden", "paused"])("releases an idle detail channel when %s", async mode => {
  function Detail({ visible, interval }: { visible: boolean; interval: number }) {
    return <MonitorVisible.Provider value={visible}><Snapshot interval={interval} /></MonitorVisible.Provider>;
  }
  function Snapshot({ interval }: { interval: number }) {
    useMonitorSnapshot("p", () => backend.serverStatsProcesses("p"), interval);
    return null;
  }

  await act(async () => { view = create(<Detail visible interval={5000} />); });
  await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
  expect(backend.serverStatsProcesses).toHaveBeenCalledTimes(4);
  expect(backend.serverStatsStop).not.toHaveBeenCalledWith("p", false);

  await act(async () => {
    if (mode === "unmounted") view.update(<></>);
    else if (mode === "panel hidden") view.update(<Detail visible={false} interval={5000} />);
    else view.update(<Detail visible interval={0} />);
  });
  expect(backend.serverStatsStop).toHaveBeenCalledExactlyOnceWith("p", false);
});

function Dock({ visible, pane = "p" }: { visible: boolean; pane?: string }) {
  return (
    <ServerMonitorPanel visible={visible} preferredPaneId={pane} intervalMs={0} onIntervalChange={() => {}}
      alerts={{ enabled: false, cpu: 90, mem: 90, disk: 90 }} onAlertsChange={() => {}}
      targets={["p", "q"].map(paneId => ({ paneId, title: paneId, summary: "ssh" }))} />
  );
}

async function openPage(index: number) {
  await act(async () => { view = create(<Dock visible />); });
  const tabs = view.root.findByProps({ className: "seg-tabs mon-main-tabs" });
  await act(async () => { tabs.findAllByType("button")[index].props.onClick(); });
}

const dockerTabs = () => view.root.findByProps({ className: "seg-tabs mon-subtabs mon-subtabs-5" }).findAllByType("button");
const command = () => view.root.findByProps({ className: "mon-row-actions" }).findAllByType("button")[0];
async function openCompose() {
  await openPage(3);
  await act(async () => { dockerTabs()[4].props.onClick(); });
}

async function evictList() {
  await act(async () => { view.update(<Dock visible={false} />); });
  await act(async () => { await vi.advanceTimersByTimeAsync(20_000); });
  expect(view.root.findAllByProps({ className: "mon-subview" })).toHaveLength(0);
}

it("retains Compose progress and failure across list eviction and isolates other panes", async () => {
  let fail!: (reason: Error) => void;
  const action = vi.mocked(backend.serverStatsComposeAction);
  action.mockImplementationOnce(() => new Promise<string>((_, reject) => { fail = reject; }));
  await openCompose();
  const trigger = command().props.onClick;
  await act(async () => { trigger(); trigger(); });
  expect(action).toHaveBeenCalledTimes(1);
  expect(command().props.disabled).toBe(true);
  await evictList();
  await act(async () => { view.update(<Dock visible />); });
  expect(dockerTabs()[4].props.className).toBe("active");
  expect(command().props.disabled).toBe(true);
  await evictList();
  await act(async () => { fail(new Error("compose-test-failure")); });
  await act(async () => { view.update(<Dock visible pane="q" />); });
  expect(JSON.stringify(view.toJSON())).not.toContain("compose-test-failure");
  await act(async () => { view.update(<Dock visible />); });
  expect(JSON.stringify(view.toJSON())).toContain("compose-test-failure");
  expect(command().props.disabled).toBe(false);
  expect(action).toHaveBeenCalledTimes(1);
  await act(async () => { dockerTabs()[0].props.onClick(); });
  expect(dockerTabs()[0].props.className).toBe("active");
});

it("keeps process view options across panes while replacing data and selection", async () => {
  await openPage(2);
  const tools = () => view.root.findByProps({ className: "mon-tools" });
  const input = () => tools().findByType("input");
  const sort = () => tools().findByType("select");
  const buttons = () => tools().findAllByType("button");
  await act(async () => {
    input().props.onChange({ target: { value: "mysql" } });
    sort().props.onChange({ target: { value: "rss" } });
    buttons()[1].props.onClick();
    buttons()[2].props.onClick();
  });
  await act(async () => { view.root.findByProps({ title: "mysql-p" }).props.onClick(); });
  for (const pane of ["q", "p"]) {
    await act(async () => { view.update(<Dock visible pane={pane} />); });
    expect(input().props.value).toBe("mysql");
    expect(sort().props.value).toBe("rss");
    expect(sort().props.disabled).toBe(true);
    expect(buttons()[2].props.className).not.toContain("active");
    expect(view.root.findByProps({ title: "mysql-" + pane }).props.className).not.toContain("selected");
    expect(view.root.findAllByProps({ className: "mon-action-bar" })).toHaveLength(0);
  }
});

it("disables conflicting context commands, keeps copy available and explains stale clicks", async () => {
  let done!: (value: string) => void;
  const action = vi.mocked(backend.serverStatsProcessAction);
  action.mockImplementationOnce(() => new Promise(resolve => { done = resolve; }));
  await openPage(2);
  const rightClick = async (process: string) => {
    await act(async () => { view.root.find(node => node.type === "tr" && node.props.title === process).props.onContextMenu({}); });
    return menu.mock.calls[menu.mock.calls.length - 1][1];
  };
  const first = await rightClick("mysql-p");
  await act(async () => { first[0].onClick(); });
  const second = await rightClick("node-p");
  expect(second[0].disabled).toBe(true);
  expect(second[second.length - 1].disabled).not.toBe(true);
  await act(async () => { first[0].onClick(); });
  expect(action).toHaveBeenCalledTimes(1);
  expect(JSON.stringify(view.toJSON())).toContain("本次操作未发送");
  await act(async () => { done("ok"); });
  expect((await rightClick("node-p"))[0].disabled).toBe(false);
});

it("reports a Docker action that lost the race while its confirmation was open", async () => {
  let accept!: () => void;
  let complete!: (value: string) => void;
  confirm.mockImplementationOnce(() => new Promise(resolve => { accept = () => resolve(true); }));
  const action = vi.mocked(backend.serverStatsDockerAction);
  action.mockImplementationOnce(() => new Promise(resolve => { complete = resolve; }));
  vi.mocked(backend.serverStatsDocker).mockResolvedValueOnce([
    "@@docker_status ok", "@@docker_containers",
    "aaaa11112222|web|nginx|running|Up||1 day", "bbbb11112222|db|redis|running|Up||1 day", "@@end",
  ].join("\n"));
  await openPage(3);
  const rightClick = async (index: number) => {
    const cards = view.root.findAll(node => node.type === "div" && node.props.className?.startsWith("mon-docker-card "));
    await act(async () => { cards[index].props.onContextMenu({}); });
    return menu.mock.calls[menu.mock.calls.length - 1][1];
  };
  const first = await rightClick(0);
  const remove = first.find((item: { label?: string }) => item.label === i18n.t("monitor.dockerRemoveForce"));
  await act(async () => { remove.onClick(); });
  expect(confirm).toHaveBeenCalledOnce();
  const second = await rightClick(1);
  await act(async () => { second[0].onClick(); });
  expect((await rightClick(0))[0].disabled).toBe(true);
  await act(async () => { accept(); });
  expect(action).toHaveBeenCalledTimes(1);
  expect(action.mock.calls[0][1]).toBe("container_stop");
  expect(JSON.stringify(view.toJSON())).toContain("本次操作未发送");
  await act(async () => { complete("ok"); });
});

it.each(["remount", "window hidden", "other pane"])("reloads the correct paused Compose list on completion (%s)", async mode => {
  let done!: (value: string) => void;
  vi.mocked(backend.serverStatsComposeAction).mockImplementationOnce(() => new Promise(resolve => { done = resolve; }));
  await openCompose();
  await act(async () => { command().props.onClick(); });
  if (mode === "remount") {
    await evictList();
    await act(async () => { view.update(<Dock visible />); });
  } else if (mode === "window hidden") {
    await act(async () => { doc.hidden = true; doc.dispatchEvent(new Event("visibilitychange")); });
  } else {
    await act(async () => { view.update(<Dock visible pane="q" />); });
    await act(async () => { dockerTabs()[4].props.onClick(); });
    expect(command().props.disabled).toBe(false);
  }
  const load = vi.mocked(backend.serverStatsCompose);
  const before = load.mock.calls.length;
  load.mockResolvedValueOnce('@@compose_status ok\n@@compose_ls\n[{"Name":"demo","Status":"exited(1)"}]\n@@compose_containers\ndemo|web|demo-web|exited|Exited|nginx\n@@end\n');
  await act(async () => { done("ok"); });
  if (mode !== "remount") {
    expect(load).toHaveBeenCalledTimes(before);
    await act(async () => {
      if (mode === "window hidden") {
        doc.hidden = false;
        doc.dispatchEvent(new Event("visibilitychange"));
      } else {
        view.update(<Dock visible />);
      }
    });
  }
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  expect(load).toHaveBeenCalledTimes(before + 1);
  expect(load).toHaveBeenLastCalledWith("p");
  expect(command().props.title).toContain("up -d");
});
