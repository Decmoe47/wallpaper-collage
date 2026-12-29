import { createRoot } from "react-dom/client";
import { useState, useEffect, useLayoutEffect, useRef, ReactNode, KeyboardEvent } from "react";
import {
  FluentProvider,
  Button,
  Input,
  Dropdown,
  Option,
  Tooltip,
  Checkbox,
  ToggleButton,
  Switch,
  TabList,
  Tab,
  Menu,
  MenuTrigger,
  MenuPopover,
  MenuList,
  MenuItem,
  ProgressBar,
  Toolbar,
  ToolbarButton,
  ToolbarDivider,
  Badge,
  MenuGroup,
  MenuGroupHeader,
  MenuDivider,
  SpinButton,
  Title3,
  Body1Strong,
  Caption1,
  SearchBox,
  createLightTheme,
} from "@fluentui/react-components";
import { createPresenceComponent, motionTokens } from "@fluentui/react-motion";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  ImageMultipleRegular,
  GridRegular,
  SettingsRegular,
  PowerRegular,
  WindowRegular,
  TimerRegular,
  ChevronDownRegular,
  InfoRegular,
  FolderOpenRegular,
  ArrowShuffleRegular,
  SaveRegular,
  DesktopRegular,
  OptionsRegular,
  DismissRegular,
  ImageAddRegular,
  FolderAddRegular,
  ArrowSyncRegular,
  CopyRegular,
  FolderListRegular,
  DeleteRegular,
  EyeOffRegular,
  EyeRegular,
  KeyboardRegular,
} from "@fluentui/react-icons";
import "./style.css";

type Photo = {
  name: string;
  thumbnail: string;
  excluded: boolean;
  excluded_by_folder: boolean;
  left: number;
  top: number;
  wide: number;
  tall: number;
};
type Source = { path: string; disabled: boolean; folder: boolean; recursive: boolean };
const historySourceLabels = {
  manual: "手动重新拼贴",
  scheduled: "定时自动生成",
  preview_update: "调整后生成",
  unknown: "来源未知",
};
type HistoryGroup = {
  generated_at: number;
  source: keyof typeof historySourceLabels;
  count: number;
  photos: Photo[];
};
type PhotoView = "preview" | "library" | "history";

const placeholderThumbnail =
  "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 70'%3E%3Crect width='100%25' height='100%25' fill='%23eee'/%3E%3Cpath d='M20 52l18-20 12 12 10-10 20 18z' fill='%23bbb'/%3E%3C/svg%3E";

const MenuMotion = createPresenceComponent({
  enter: {
    // Use the same placement direction as Fluent UI's default menu motion.
    keyframes: [
      {
        opacity: 0,
        translate: "calc(var(--fui-positioning-slide-direction-x, 0px) * 6) calc(var(--fui-positioning-slide-direction-y, 0px) * 6)",
      },
      { opacity: 1, translate: "0px 0px" },
    ],
    duration: motionTokens.durationFast,
    easing: motionTokens.curveDecelerateMid,
  },
  exit: [],
});

// Slide the pane and resize the available canvas in the same animation.
// The open margin stays at zero so manual resizing follows the pointer directly.
const PaneMotion = createPresenceComponent(({ element }) => {
  const timing = {
    duration: motionTokens.durationNormal,
    easing: motionTokens.curveDecelerateMin,
  };
  const open = { marginRight: "0px" };
  const closed = { marginRight: `-${element.getBoundingClientRect().width}px` };
  return {
    enter: { ...timing, keyframes: [closed, open] },
    exit: { ...timing, keyframes: [open, closed] },
  };
});

function SourcePath({ path }: { path: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const node = ref.current!;
    const trimmed = path.replace(/[\\/]+$/, "");
    const split = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
    const name = trimmed.slice(split + 1) || path;
    const prefix = Array.from(trimmed.slice(0, split));
    const observer = new ResizeObserver(() => {
      const fits = (text: string) => {
        node.textContent = text;
        return node.scrollWidth <= node.clientWidth;
      };
      if (fits(path)) return;
      const suffix = "…" + trimmed.slice(split);
      const keepParent = split > 0 && fits(suffix);
      if (!keepParent && fits(name)) return;
      const chars = keepParent ? prefix : Array.from(name);
      const shorten = (n: number) =>
        chars.slice(0, n).join("") + (keepParent ? suffix : "…");
      let low = 0, high = chars.length;
      while (low + 1 < high) {
        const mid = Math.floor((low + high) / 2);
        if (fits(shorten(mid))) low = mid;
        else high = mid;
      }
      node.textContent = shorten(low);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [path]);
  return (
    <Tooltip content={path} relationship="label">
      <span className="grow" ref={ref} tabIndex={0} />
    </Tooltip>
  );
}

function SidePanel({ sources, visible, onExit, children }: {
  sources: boolean;
  visible: boolean;
  onExit: () => void;
  children: ReactNode;
}) {
  const key = sources ? "sourcesWidth" : "layoutWidth";
  const initial = sources ? 280 : 328;
  const panelRef = useRef<HTMLElement>(null);
  const [toolsWidth, setToolsWidth] = useState(0);
  useLayoutEffect(() => {
    const tools = panelRef.current?.querySelector(".sourceTools");
    if (!tools) return;
    const observer = new ResizeObserver(() => {
      const controls = tools.parentElement!;
      const inset = tools.getBoundingClientRect().left - controls.getBoundingClientRect().left;
      setToolsWidth(Math.ceil(tools.getBoundingClientRect().width + inset * 2));
    });
    observer.observe(tools);
    return () => observer.disconnect();
  }, [visible, sources]);
  const min = sources ? Math.max(240, toolsWidth) : 312;
  const [viewport, setViewport] = useState(window.innerWidth);
  const [widths, setWidths] = useState(() => ({
    sourcesWidth: Number(localStorage.getItem("sourcesWidth")) || 280,
    layoutWidth: Number(localStorage.getItem("layoutWidth")) || 328,
  }));
  const [dragging, setDragging] = useState(false);
  const origin = useRef(0);
  useEffect(() => {
    const resize = () => setViewport(window.innerWidth);
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);
  const max = Math.max(min, viewport - 420);
  const clamp = (n: number) => Math.round(Math.max(min, Math.min(max, n)));
  const width = clamp(widths[key]);
  const setPreferred = (value: number) => setWidths(prev => ({ ...prev, [key]: value }));
  const save = (n: number) => {
    setPreferred(clamp(n));
    localStorage.setItem(key, String(clamp(n)));
  };
  const pane = (
    <aside ref={panelRef} className={sources ? "sources" : ""} aria-labelledby="panel-title"
      inert={!visible}
      style={{ width, transition: dragging ? "none" : undefined }}>
      <div className="splitter" role="separator" tabIndex={0}
        aria-label="调整侧栏宽度" aria-orientation="vertical"
        aria-valuemin={min} aria-valuemax={max} aria-valuenow={width}
        title="拖动调整宽度，双击恢复默认"
        onDoubleClick={() => save(initial)}
        onPointerDown={e => {
          if (e.button !== 0) return;
          const currentWidth = e.currentTarget.parentElement!.clientWidth;
          setPreferred(currentWidth);
          setDragging(true);
          origin.current = currentWidth + e.clientX;
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={e => {
          if (e.currentTarget.hasPointerCapture(e.pointerId))
            setPreferred(clamp(origin.current - e.clientX));
        }}
        onLostPointerCapture={() => {
          setDragging(false);
          save(width);
        }}
        onKeyDown={e => {
          if (e.key === "ArrowLeft") save(width + 8);
          else if (e.key === "ArrowRight") save(width - 8);
          else if (e.key === "Home") save(min);
          else if (e.key === "End") save(max);
          else return;
          e.preventDefault();
        }}
      />
      {children}
    </aside>
  );
  return (
    <PaneMotion visible={visible} appear unmountOnExit onMotionFinish={(_, { direction }) => {
      if (direction === "exit") onExit();
    }}>
      {pane}
    </PaneMotion>
  );
}

const send = (name: string, value: unknown = null, patch: object = {}) =>
  invoke("action", { name, value, patch });
function App() {
  const [s, set] = useState<Record<string, any>>({});
  const [lastPanel, setLastPanel] = useState("");
  const gallery = useRef<HTMLDivElement>(null);
  const requestedCapacity = useRef(24);
  const [gallerySize, setGallerySize] = useState({ columns: 6, rows: 4 });
  const [recordingHotkey, setRecordingHotkey] = useState(false);
  const recordingModifiers = useRef(new Set<string>());
  const hotkeyInput = useRef<HTMLInputElement>(null);
  const page = s.screen_page || 0;
  const captureHotkey = (event: {
    key: string;
    code?: string;
    ctrlKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
    metaKey: boolean;
    getModifierState?: (key: any) => boolean;
    preventDefault: () => void;
  }) => {
    if (!recordingHotkey) return;
    event.preventDefault();
    if (event.key === "Escape" || event.code === "Escape") {
      recordingModifiers.current.clear();
      send("hotkey_recording_cancelled");
      setRecordingHotkey(false);
      return;
    }
    const modifier = event.key === "Control" || event.code === "ControlLeft" || event.code === "ControlRight"
      ? "Ctrl"
      : event.key === "Alt" || event.code === "AltLeft" || event.code === "AltRight"
        ? "Alt"
        : event.key === "Shift" || event.code === "ShiftLeft" || event.code === "ShiftRight"
          ? "Shift"
          : event.key === "Meta" || event.code === "MetaLeft" || event.code === "MetaRight"
            ? "Win"
            : undefined;
    if (modifier) {
      recordingModifiers.current.add(modifier);
      return;
    }
    const key = event.code?.match(/^Key([A-Z])$/)?.[1]
      ?? event.code?.match(/^Digit([0-9])$/)?.[1]
      ?? (event.key.length === 1 ? event.key.toUpperCase() : event.key);
    const isFunctionKey = /^F(?:[1-9]|1[0-2])$/.test(key);
    if (!/^[A-Z0-9]$/.test(key) && !isFunctionKey) return;
    const modifiers = [
      (event.ctrlKey || event.getModifierState?.("Control")) && "Ctrl",
      (event.altKey || event.getModifierState?.("Alt")) && "Alt",
      (event.shiftKey || event.getModifierState?.("Shift")) && "Shift",
      (event.metaKey || event.getModifierState?.("Meta")) && "Win",
      ...recordingModifiers.current,
    ].filter((value, index, values) => value && values.indexOf(value) === index);
    if (!modifiers.length && !isFunctionKey) return;
    send("hotkey_changed", [...modifiers, key].join("+"));
    recordingModifiers.current.clear();
    setRecordingHotkey(false);
  };
  useEffect(() => {
    if (!recordingHotkey) return;
    hotkeyInput.current?.focus();
    const listener = (event: globalThis.KeyboardEvent) => captureHotkey(event);
    const release = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Control") recordingModifiers.current.delete("Ctrl");
      else if (event.key === "Alt") recordingModifiers.current.delete("Alt");
      else if (event.key === "Shift") recordingModifiers.current.delete("Shift");
      else if (event.key === "Meta") recordingModifiers.current.delete("Win");
      else captureHotkey(event);
    };
    recordingModifiers.current.clear();
    window.addEventListener("keydown", listener, true);
    window.addEventListener("keyup", release, true);
    return () => {
      window.removeEventListener("keydown", listener, true);
      window.removeEventListener("keyup", release, true);
      recordingModifiers.current.clear();
    };
  }, [recordingHotkey]);
  useLayoutEffect(() => {
    if (page !== 1 || !gallery.current) return;
    let timer: number | undefined;
    const observer = new ResizeObserver(([{ contentRect }]) => {
      const columns = Math.max(1, Math.min(16, Math.round((contentRect.width + 12) / 180)));
      const rows = Math.max(1, Math.min(16, Math.round((contentRect.height + 12) / 192)));
      setGallerySize(previous => previous.columns === columns && previous.rows === rows
        ? previous : { columns, rows });
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        const capacity = columns * rows;
        if (capacity === requestedCapacity.current) return;
        requestedCapacity.current = capacity;
        send("resize_library", capacity);
      }, 120);
    });
    observer.observe(gallery.current);
    return () => {
      observer.disconnect();
      window.clearTimeout(timer);
    };
  }, [page]);
  useEffect(() => {
    const sub = listen<object>("state", (e) =>
      set((prev) => ({ ...prev, ...e.payload })),
    );
    sub.then(() => send("init"));
    return () => {
      sub.then((f) => f());
    };
  }, []);
  if (!s.app_version) return <ProgressBar />;
  const busy = !!s.busy;
  const galleryCapacity = gallerySize.columns * gallerySize.rows;
  const resizingGallery = galleryCapacity !== (s.library_page_size ?? 24);
  const historyGroups = (s.history_groups ?? []) as HistoryGroup[];
  const historyPhotoCount = historyGroups.reduce((count, group) => count + group.photos.length, 0);
  const panel = s.panel || "";
  const visiblePanel = (page === 0 || (page === 1 && panel === "来源")) ? panel : "";
  if (visiblePanel && visiblePanel !== lastPanel) setLastPanel(visiblePanel);
  if (page >= 2 && lastPanel) setLastPanel("");
  const renderedPanel = visiblePanel || lastPanel;
  const edit = (key: string, v: unknown) => set({ ...s, [key]: v });
  const button = (
    label: string,
    action: string,
    disabled = false,
    value: unknown = null,
    primary = false,
  ) => (
    <Button
      appearance={primary ? "primary" : "secondary"}
      disabled={busy || disabled}
      onClick={() => send(action, value)}
    >
      {label}
    </Button>
  );
  const toggle = (
    label: string,
    key: string,
    action = key + "_changed",
    disabled = false,
  ) => (
    <Switch
      labelPosition="before"
      label={label}
      disabled={busy || disabled}
      checked={!!s[key]}
      onChange={(_, d) =>
        key === "crop"
          ? send("change_crop", d.checked)
          : send(action, null, { [key]: d.checked })
      }
    />
  );
  const select = (
    key: string,
    items: string[],
    action: string,
    patch = true,
    disabled = false,
  ) => (
    <Dropdown
      positioning={{
        position: "below", align: "start", offset: 4,
        pinned: page !== 2, fallbackPositions: ["above-start"],
      }}
      onOpenChange={(event, { open }) => {
        if (!open || !(event.target instanceof Element)) return;
        const trigger = event.target.closest(".controls .fui-Dropdown");
        if (!trigger) return;
        // Make room in the scroll pane once aria-expanded has changed.
        requestAnimationFrame(() => trigger.scrollIntoView({ block: "nearest", inline: "nearest" }));
      }}
      aria-label={key === "emphasis" ? "主体突出" : items.join(" / ")}
      disabled={(busy && action !== "filter") || disabled}
      value={items[key === "emphasis" ? (s[key] - 15) / 40 : s[key] ?? 0]}
      selectedOptions={[String(s[key] ?? 0)]}
      onOptionSelect={(_, d) => {
        if (d.optionValue === undefined) return;
        const value = Number(d.optionValue);
        send(action === "filter" ? "change_page" : action,
          action === "filter" ? 0 : value, patch ? { [key]: value } : {});
      }}
    >
      {items.map((x, j) => (
        <Option key={j} value={String(key === "emphasis" ? 15 + j * 40 : j)}>{x}</Option>
      ))}
    </Dropdown>
  );
  const field = (key: string, action: string, disabled = false) => (
    <Input
      aria-label={key}
      disabled={busy || disabled}
      value={s[key] || ""}
      onChange={(_, d) => edit(key, d.value)}
      onKeyDown={(e) => {
        if (e.key === "Enter") e.currentTarget.blur();
      }}
      onBlur={() =>
        send(
          action,
          null,
          action === "change_size"
            ? { output_width: s.output_width, output_height: s.output_height }
            : { [key]: s[key] },
        )
      }
    />
  );
  const spin = (key: string, min: number, max: number, step = 1) => {
    const stepButton = (direction: number) => ({
      // A preview can disable the button before mouseup reaches Fluent's repeat handler.
      onMouseDownCapture: (event: React.MouseEvent<HTMLButtonElement>) => event.stopPropagation(),
      onClick: () => {
        const value = Math.min(max, Math.max(min, s[key] + direction * step));
        if (value !== s[key]) send("change_" + key, value);
      },
    });
    return (
      <SpinButton
        aria-label={key}
        disabled={busy}
        min={min}
        max={max}
        step={step}
        value={s[key]}
        incrementButton={stepButton(1)}
        decrementButton={stepButton(-1)}
        onChange={(_, d) =>
          send("change_" + key, d.value ?? Number(d.displayValue))
        }
      />
    );
  };
  const photo = (p: Photo, j: number, view: PhotoView = "preview") => {
    const inGrid = view !== "preview";
    const history = view === "history";
    return (
    <Menu key={j} openOnContext surfaceMotion={{
      children: (_, { children, ...motion }) => <MenuMotion {...motion}>{children}</MenuMotion>,
    }}>
      <MenuTrigger disableButtonEnhancement>
        <button
          title={p.name}
          aria-label={p.name + (p.excluded_by_folder ? "，来源已禁用" : p.excluded ? "，已排除" : "")}
          className={inGrid ? "photo" : "tile"}
          style={
            inGrid
              ? {}
              : {
                  left: p.left * 100 + "%",
                  top: p.top * 100 + "%",
                  width: p.wide * 100 + "%",
                  height: p.tall * 100 + "%",
                }
          }
          onClick={() =>
            view === "library" && !busy && !p.excluded_by_folder && send("toggle_photo", j)
          }
        >
          {inGrid && (
            <>
              <img
                style={{
                  opacity: view === "library" && (p.excluded || p.excluded_by_folder) ? 0.4 : 1,
                }}
                src={p.thumbnail || placeholderThumbnail}
              />
              {view === "library" && (p.excluded || p.excluded_by_folder) && (
                <Badge className="excluded" color="important" icon={<EyeOffRegular />}>
                  {p.excluded_by_folder ? "来源已禁用" : "已排除"}
                </Badge>
              )}
              <span className="photoName">{p.name}</span>
            </>
          )}
        </button>
      </MenuTrigger>
      <MenuPopover className="photoMenu">
        <MenuList>
          <MenuGroup>
            <MenuGroupHeader className="filename" title={p.name}>{p.name}</MenuGroupHeader>
            <MenuDivider />
            <MenuItem icon={<CopyRegular />}
              onClick={() => send(
                history ? "copy_history_photo" : view === "library" ? "copy_library_photo" : "copy_preview_photo",
                j,
              )}>
              复制图片
            </MenuItem>
            <MenuItem icon={<FolderOpenRegular />}
              onClick={() =>
                send(history ? "reveal_history_photo" : view === "library" ? "reveal_library_photo" : "reveal_preview_photo", j)
              }
            >
              打开文件位置
            </MenuItem>
            <MenuItem icon={p.excluded ? <EyeRegular /> : <EyeOffRegular />}
              disabled={history || busy || p.excluded_by_folder}
              onClick={() =>
                send(view === "library" ? "toggle_photo" : "toggle_preview_photo", j)
              }
            >
              {p.excluded ? "取消排除" : "排除图片"}
            </MenuItem>
          </MenuGroup>
        </MenuList>
      </MenuPopover>
    </Menu>
    );
  };
  const dir = (key: string, label: string) => (
    <div className="row">
      <div className="grow">
        {label}
        <Caption1 title={s[key + "_directory"]}>{s[key + "_directory"] || "未选择目录"}</Caption1>
      </div>
      {button("选择目录", "pick_" + key + "_directory")}
      {s[key + "_directory"] && (
        <Button appearance="subtle" icon={<DismissRegular />} disabled={busy}
          title={"清除" + label} aria-label={"清除" + label}
          onClick={() => send("clear_" + key + "_directory")} />
      )}
    </div>
  );
  const row = (label: string, content: ReactNode) => (
    <div className="row">
      <span className="grow">{label}</span>
      {content}
    </div>
  );
  const open = (name: string) =>
    send("view", null, { panel: name === panel ? "" : name });
  const search = (key: string, action: string) => {
    const query = s[key] || "";
    const submit = () => send(action, 0, { [key]: query });
    return (
      <>
        <SearchBox
          aria-label="搜索文件名"
          placeholder="搜索文件名"
          value={query}
          onChange={(_, d) => edit(key, d.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) submit();
          }}
        />
        <Button onClick={submit}>搜索</Button>
      </>
    );
  };
  const tools = page === 4 ? (
    <Toolbar aria-label="历史搜索">
      <span className="grow" />
      {search("history_query", "history_page")}
    </Toolbar>
  ) : (
    <Toolbar aria-label="拼贴工具">
      <ToolbarButton
        icon={<FolderOpenRegular />}
        appearance={panel === "来源" ? "subtle" : "transparent"}
        onClick={() => open("来源")}
      >
        图片来源 · {s.source_details?.length || 0}
      </ToolbarButton>
      {page === 0 && (
        <>
          <ToolbarButton icon={<OptionsRegular />} onClick={() => open("布局")}>
            布局与尺寸
          </ToolbarButton>
          <ToolbarDivider />
          <ToolbarButton
            icon={<ArrowShuffleRegular />}
            disabled={busy || !s.has_assets}
            onClick={() => send("regenerate")}
          >
            重新拼贴
          </ToolbarButton>
          <span className="grow" />
          <ToolbarButton
            icon={<SaveRegular />}
            disabled={busy || !s.has_preview}
            onClick={() => send("save_wallpaper")}
          >
            另存为
          </ToolbarButton>
          <Button
            appearance="primary"
            icon={<DesktopRegular />}
            disabled={busy || !s.has_preview}
            onClick={() => send("set_wallpaper")}
          >
            设为壁纸
          </Button>
        </>
      )}
      {page === 1 && (
        <>
          <ToolbarButton
            icon={<ArrowSyncRegular />}
            disabled={busy}
            onClick={() => send("refresh")}
          >
            刷新
          </ToolbarButton>
          <span className="grow" />
          {search("library_query", "change_page")}
          {select(
            "library_exclusion_filter",
            ["全部图片", "仅显示已排除", "仅显示未排除"],
            "filter",
          )}
        </>
      )}
    </Toolbar>
  );
  let historyIndex = 0;
  return (
    <div className="shell">
      <header className="top">
        <TabList
          selectedValue={page}
          onTabSelect={(_, d) => send("open_page", d.value)}
        >
          {["画布", "图库", "历史", "设置", "关于"].map((x, j) => (
            <Tab
              key={j}
              value={[0, 1, 4, 2, 3][j]}
              icon={
                [
                  <GridRegular />,
                  <ImageMultipleRegular />,
                  <ImageMultipleRegular />,
                  <SettingsRegular />,
                  <InfoRegular />,
                ][j]
              }
            >
              {x}
              {j === 4 && s.update_available ? " •" : ""}
            </Tab>
          ))}
        </TabList>
      </header>
      {(page < 2 || page === 4) && tools}
      <main>
        {page === 0 && (
          <section className="canvas">
            <div className="stage">
              {s.preview ? (
                <div
                  className="frame"
                  style={{
                    aspectRatio: s.preview_aspect,
                    width: "min(100cqw, " + 100 * s.preview_aspect + "cqh)",
                  }}
                >
                  <img src={s.preview} />
                  {s.preview_images?.map((p: Photo, j: number) => photo(p, j))}
                </div>
              ) : busy ? (
                <span>{s.status}</span>
              ) : (
                <div className="empty">
                  <ImageMultipleRegular fontSize={52} />
                  <Title3>选择拼贴素材</Title3>
                  <div className="row">
                    <Button
                      icon={<FolderAddRegular />}
                      appearance="primary"
                      onClick={() => send("add_folder")}
                    >
                      添加文件夹
                    </Button>
                    <Button
                      icon={<ImageAddRegular />}
                      onClick={() => send("add_files")}
                    >
                      添加图片
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </section>
        )}
        {page === 1 && (
          <section className="library">
            <div className="grid" ref={gallery} aria-busy={busy || resizingGallery}
              style={{
                gridTemplateColumns: `repeat(${gallerySize.columns}, minmax(0, 1fr))`,
                gridTemplateRows: `repeat(${gallerySize.rows}, minmax(0, 1fr))`,
              }}>
              {s.photos?.slice(0, galleryCapacity).map((p: Photo, j: number) => photo(p, j, "library"))}
            </div>
            <header className="pager">
              <span className="grow" title={s.library_summary + "　" + s.library_range}>
                {s.library_summary}　{s.library_range}
              </span>
              {button("上一页", "change_page", resizingGallery || !s.page, s.page - 1)}
              {(s.page || 0) + 1} / {s.pages || 1}
              {button(
                "下一页",
                "change_page",
                resizingGallery || !(s.page + 1 < s.pages),
                s.page + 1,
              )}
            </header>
          </section>
        )}

        {page === 4 && (
          <section className="library history">
            <div className="history-list">
              {historyGroups.map((group, groupIndex) => {
                const start = historyIndex;
                historyIndex += group.photos.length;
                return (
                  <section className="history-batch" key={`${group.generated_at}-${start}`}>
                    <header>
                      <Menu openOnContext surfaceMotion={{
                        children: (_, { children, ...motion }) => <MenuMotion {...motion}>{children}</MenuMotion>,
                      }}>
                        <MenuTrigger disableButtonEnhancement>
                          <Button appearance="subtle" size="small" title="右键打开拼贴菜单">
                            <Body1Strong>
                              {new Date(group.generated_at * 1000).toLocaleString("zh-CN", { hour12: false })}
                            </Body1Strong>
                          </Button>
                        </MenuTrigger>
                        <MenuPopover>
                          <MenuList>
                            <MenuItem icon={<ArrowShuffleRegular />} disabled={busy}
                              onClick={() => send("replay_history", groupIndex)}>
                              重新拼贴
                            </MenuItem>
                          </MenuList>
                        </MenuPopover>
                      </Menu>
                      <Caption1>{historySourceLabels[group.source]}</Caption1>
                      <Caption1>
                        {s.history_filtered
                          ? `匹配 ${group.photos.length} / ${group.count} 张`
                          : `${group.count} 张图片`}
                      </Caption1>
                    </header>
                    <div className="history-grid">
                      {group.photos.map((p, j) => photo(p, start + j, "history"))}
                    </div>
                  </section>
                );
              })}
              {!busy && !historyGroups.length && (
                <div className="empty">
                  <ImageMultipleRegular fontSize={52} />
                  <Title3>{s.history_filtered ? "未找到匹配的历史图片" : "暂无图片使用历史"}</Title3>
                </div>
              )}
            </div>
            <header className="pager">
              <span className="grow">
                {s.history_filtered
                  ? `本页匹配 ${historyPhotoCount} 张`
                  : historyPhotoCount > 0
                  ? `本页 ${historyPhotoCount} 张 · 按完整批次分页`
                  : "按完整批次分页，每页约 24 张"}
              </span>
              {button("上一页", "history_page", !(s.history_page > 0), (s.history_page || 0) - 1)}
              {(s.history_page || 0) + 1} / {s.history_pages || 1}
              {button(
                "下一页",
                "history_page",
                !(s.history_page + 1 < s.history_pages),
                (s.history_page || 0) + 1,
              )}
            </header>
          </section>
        )}
        {page < 2 && renderedPanel && (
          <SidePanel
            sources={renderedPanel === "来源"}
            visible={!!visiblePanel}
            onExit={() => setLastPanel("")}
          >
            <div className="panelHeading">
              <Body1Strong id="panel-title">
                {renderedPanel === "来源" ? "图片来源" : "布局与尺寸"}
              </Body1Strong>
              <Button icon={<DismissRegular />} aria-label="关闭窗格" onClick={() => open("")} />
            </div>
            <div className="controls" key={renderedPanel}>
              {renderedPanel === "来源" ? (
                <>
                  <Toolbar aria-label="添加与刷新" className="sourceTools">
                    <ToolbarButton icon={<FolderAddRegular />} aria-label="添加文件夹" title="添加文件夹" disabled={busy} onClick={() => send("add_folder")}>
                      <span className="sourceLabel">添加文件夹</span>
                    </ToolbarButton>
                    <ToolbarButton icon={<ImageAddRegular />} aria-label="添加图片" title="添加图片" disabled={busy} onClick={() => send("add_files")}>
                      <span className="sourceLabel">添加图片</span>
                    </ToolbarButton>
                    <ToolbarDivider />
                    <ToolbarButton icon={<ArrowSyncRegular />} aria-label="刷新" title="刷新" disabled={busy} onClick={() => send("refresh")} />
                  </Toolbar>
                  <ul className="sourceList" aria-label="图片来源">
                    {!s.source_details?.length && <li>尚未添加来源</li>}
                    {s.source_details?.map((source: Source, index: number) => (
                      <li key={source.path} className={source.disabled ? "disabledSource" : ""}>
                        <Checkbox checked={!source.disabled} disabled={busy}
                          aria-label={"启用 " + source.path} onChange={() => send("toggle_source", index)} />
                        <SourcePath path={source.path} />
                        {source.folder && (
                          <Tooltip relationship="label" content="包含子文件夹">
                            <ToggleButton appearance="subtle" disabled={busy}
                              checked={source.recursive} icon={<FolderListRegular />}
                              onClick={() => send("toggle_recursion", index)} />
                          </Tooltip>
                        )}
                        <Tooltip relationship="label" content="打开">
                          <Button appearance="subtle" disabled={busy} icon={<FolderOpenRegular />}
                            onClick={() => send("open_source", index)} />
                        </Tooltip>
                        <Tooltip relationship="label" content="移除">
                          <Button appearance="subtle" disabled={busy} icon={<DeleteRegular />}
                            onClick={() => send("remove_source", index)} />
                        </Tooltip>
                      </li>
                    ))}
                  </ul>
                </>
              ) : (
                <>
                  <b>拼贴布局</b>
                  {row(
                    "拼贴张数",
                    <>
                      {spin("minimum_count", 2, s.maximum_count)}至
                      {spin("maximum_count", s.minimum_count, 16)}
                    </>,
                  )}
                  {row("单图概率 (%)", spin("single_probability", 0, 100))}
                  <Caption1>0% 只拼贴，100% 只用匹配目标尺寸的单图。中间值找不到匹配单图时改用拼贴。</Caption1>
                  {row("间距 (px)", spin("gap", 0, 32, 4))}
                  {row(
                    "主体突出",
                    select("emphasis", ["均衡", "适中", "突出"], "change_emphasis", false),
                  )}
                  {row(
                    "背景颜色",
                    select(
                      "background_index",
                      ["松墨", "暖白", "蓝灰"],
                      "change_background",
                      false,
                    ),
                  )}
                  {toggle("裁剪填充", "crop", "change_crop_toggle")}
                  <b>输出尺寸（像素）</b>
                  <div className="row">
                    {field("output_width", "change_size")}×
                    {field("output_height", "change_size")}
                    <span className="grow" />
                    {button("屏幕尺寸", "use_monitor_size")}
                  </div>
                  {row(
                    "保存格式",
                    select(
                      "format_index",
                      ["PNG", "JPEG", "WebP"],
                      "format_changed",
                    ),
                  )}
                </>
              )}
            </div>
          </SidePanel>
        )}
        {page === 2 && (
          <article className="settings">
            <Title3>设置</Title3>
            <h2>启动与关闭</h2>
            <section className="settingGroup">
              <div className="settingLine">
                <PowerRegular />
                {toggle("登录 Windows 后在系统托盘启动", "startup_enabled", "startup_changed")}
              </div>
              <div className="settingLine">
                <WindowRegular />
                <span className="grow">关闭窗口时</span>
                {select("close_behavior", ["退出应用", "最小化到托盘"], "close_behavior_changed")}
              </div>
              <div className="settingLine">
                <KeyboardRegular />
                <span className="grow">唤起快捷键</span>
                <Input ref={hotkeyInput} aria-label="唤起快捷键"
                  value={recordingHotkey ? "请按下快捷键，Esc 取消" : (s.hotkey || "Ctrl+Shift+W")}
                  readOnly onKeyDown={captureHotkey} />
                <Button appearance={recordingHotkey ? "primary" : "secondary"}
                  onClick={() => {
                    recordingModifiers.current.clear();
                    send("hotkey_recording_started");
                    setRecordingHotkey(true);
                  }}
                  onKeyDown={captureHotkey}>
                  {recordingHotkey ? "录制中" : "重设"}
                </Button>
                <Button appearance="secondary" onClick={() => {
                  recordingModifiers.current.clear();
                  setRecordingHotkey(false);
                  send("hotkey_changed", "Ctrl+Shift+W");
                }}>默认</Button>
              </div>
            </section>
            <h2>壁纸与输出</h2>
            <section className="settingGroup">
              <div className="settingLine">
                <TimerRegular />
                {toggle("定时生成拼贴", "schedule_enabled")}
              </div>
              {s.schedule_enabled && (
                <div className="settingChildren scheduleChildren">
                  <div className="row">
                    <span className="grow">生成间隔</span>
                    <SpinButton aria-label="生成间隔（分钟）" min={1} max={1440}
                      disabled={busy} value={Number(s.schedule_minutes)}
                      onChange={(_, d) => {
                        const n = d.value ?? Number(d.displayValue);
                        if (Number.isInteger(n) && n >= 1 && n <= 1440)
                          send("schedule_interval_changed", null, { schedule_minutes: String(n) });
                      }} />
                    分钟
                  </div>
                  {toggle("自动设为桌面壁纸", "schedule_apply")}
                  {dir("schedule", "定时保存目录")}
                  <div className="row">
                    <span className="grow" role="status">
                      {!s.schedule_apply && !s.schedule_directory
                        ? "请开启自动设置壁纸或选择保存目录。"
                        : !s.source_details?.length && "请先添加图片来源。"}
                    </span>
                    {button("立即执行", "run_schedule_now",
                      !s.source_details?.length || (!s.schedule_apply && !s.schedule_directory))}
                  </div>
                </div>
              )}
            </section>
            <details className="settingGroup">
              <summary className="settingLine">
                <FolderOpenRegular />
                <span className="grow">
                  当前拼贴输出
                  <Caption1 title={s.current_output_directory}>
                    {s.current_output_directory || "选择目录，同步保存当前拼贴，可同时保存原图"}
                  </Caption1>
                </span>
                <ChevronDownRegular />
              </summary>
              <div className="settingChildren">
                {dir("current_output", "输出目录")}
                {toggle("包含原图", "include_source_output")}
                {row("输出方式", select("current_output_mode_index",
                  ["复制", "硬链接"], "current_output_mode_changed"))}
              </div>
            </details>
          </article>
        )}
        {page === 3 && (
          <article>
            <h2>壁纸拼贴　{s.app_version}</h2>
            <div>
              {s.update_status} {s.update_version}
            </div>
            <div className="row">
              {button("检查更新", "check_update", s.update_checking)}
              {s.update_available && button("查看新版", "open_release_page")}
              {button("GitHub 仓库", "open_repository")}
            </div>
          </article>
        )}
      </main>
      <footer>
        {busy && <ProgressBar />}
        <div className="row">
          <span className="grow">{s.status}</span>
          {page === 0 && (
            <Caption1>
              {s.preview_summary}　{s.resolution} px
            </Caption1>
          )}
          {s.reading && (
            <Button
              size="small"
              appearance="subtle"
              disabled={s.cancel_pending}
              onClick={() => send("cancel_read")}
            >
              取消读取
            </Button>
          )}
        </div>
      </footer>
    </div>
  );
}
document.addEventListener("selectstart", event => event.preventDefault());
document.addEventListener("selectionchange", () => {
  const input = document.activeElement;
  if (input instanceof HTMLInputElement && input.selectionStart !== input.selectionEnd) {
    const caret = input.selectionDirection === "backward" ? input.selectionStart : input.selectionEnd;
    input.setSelectionRange(caret, caret);
  }
});
document.addEventListener("contextmenu", event => event.preventDefault());
createRoot(document.getElementById("root")!).render(
  <FluentProvider
    theme={createLightTheme({
      10: "#020504",
      20: "#101c18",
      30: "#162e26",
      40: "#1b4034",
      50: "#205343",
      60: "#185441",
      70: "#1d604e",
      80: "#246e5b",
      90: "#489681",
      100: "#59a691",
      110: "#70b6a3",
      120: "#89c6b5",
      130: "#a3d5c6",
      140: "#bfe4d8",
      150: "#d9f1ea",
      160: "#effaf6",
    })}
  >
    <App />
  </FluentProvider>,
);
