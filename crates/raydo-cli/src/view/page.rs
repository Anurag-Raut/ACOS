//! The one self-contained page `raydo view` serves: inline CSS and JS, no CDN,
//! no external request. The token travels only in `location.search` (the URL the
//! agent opened), so every API call appends it to its own query string.

/// The page (inline CSS/JS; no network beyond this origin).
pub const PAGE: &str = r####"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Raydo live view</title>
<link rel="icon" href="data:,">
<style>
  :root {
    color-scheme: light;
    --bg: #f4f5f6; --surface: #ffffff; --tray: #e7e9eb; --line: #d3d7db; --line-strong: #a9b0b7;
    --text: #1a1d21; --muted: #59616a; --hover: #eceef0; --press: #dfe2e5;
    --agent: #1c5cab; --person: #17683a; --ok: #17683a; --bad: #b0261d; --warn: #7c4d00;
    --mark: #ff6b4a; --mark-hover: #ff8267; --mark-ink: #1f0a04; --mark-text: #ad3415;
    --focus: #1c5cab; --bezel: #23272b; --bezel-edge: #23272b;
    --shadow: 0 1px 2px rgba(20, 24, 28, .10), 0 6px 18px rgba(20, 24, 28, .12);
    --sans: system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
    --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace;
  }
  @media (prefers-color-scheme: dark) {
    :root:not([data-theme="light"]) {
      color-scheme: dark;
      --bg: #17191b; --surface: #1e2124; --tray: #121315; --line: #32363a; --line-strong: #5b6269;
      --text: #e7e9eb; --muted: #9ca3aa; --hover: #292d31; --press: #33383d;
      --agent: #8ab8f0; --person: #6cc793; --ok: #6cc793; --bad: #ff8f84; --warn: #e3b35a;
      --mark-text: #ff9279; --focus: #8ab8f0; --bezel: #2a2e32; --bezel-edge: #464c52;
      --shadow: 0 1px 2px rgba(0, 0, 0, .4), 0 8px 22px rgba(0, 0, 0, .45);
    }
  }
  :root[data-theme="dark"] {
    color-scheme: dark;
    --bg: #17191b; --surface: #1e2124; --tray: #121315; --line: #32363a; --line-strong: #5b6269;
    --text: #e7e9eb; --muted: #9ca3aa; --hover: #292d31; --press: #33383d;
    --agent: #8ab8f0; --person: #6cc793; --ok: #6cc793; --bad: #ff8f84; --warn: #e3b35a;
    --mark-text: #ff9279; --focus: #8ab8f0; --bezel: #2a2e32; --bezel-edge: #464c52;
    --shadow: 0 1px 2px rgba(0, 0, 0, .4), 0 8px 22px rgba(0, 0, 0, .45);
  }
  * { box-sizing: border-box; }
  [hidden] { display: none !important; }
  body { margin: 0; min-height: 100vh; background: var(--bg); color: var(--text); font: 14px/1.45 var(--sans); }
  button, input, textarea { font: inherit; color: inherit; }
  button { cursor: pointer; }
  button:disabled { cursor: not-allowed; }
  :focus-visible { outline: 2px solid var(--focus); outline-offset: 2px; }
  .icon { width: 22px; height: 22px; flex: none; fill: none; stroke: currentColor;
    stroke-width: 1.6; stroke-linecap: round; stroke-linejoin: round; }

  .btn { display: inline-flex; align-items: center; justify-content: center; gap: 6px; min-height: 32px;
    padding: 0 12px; border: 1px solid var(--line-strong); border-radius: 6px; background: var(--surface);
    font-size: 13px; font-weight: 500; white-space: nowrap; }
  .btn:hover:not(:disabled) { background: var(--hover); }
  .btn:active:not(:disabled) { background: var(--press); }
  .btn:disabled { color: var(--muted); border-color: var(--line); }
  .btn.primary { background: var(--text); border-color: var(--text); color: var(--surface); }
  .btn.primary:hover:not(:disabled) { opacity: .88; }
  .btn.primary:disabled { background: var(--hover); border-color: var(--line); color: var(--muted); }
  .btn.small { min-height: 28px; padding: 0 9px; font-size: 12px; }
  .btn.danger:hover:not(:disabled) { border-color: var(--bad); color: var(--bad); }
  .tool { position: relative; display: inline-grid; place-items: center; width: 40px; height: 40px; padding: 0;
    border: 0; border-radius: 6px; background: transparent; color: var(--text); }
  .tool:hover:not(:disabled) { background: var(--press); }
  .tool:disabled { color: var(--muted); opacity: .5; }
  .tool.active { background: var(--text); color: var(--surface); }
  .tool:focus-visible::after { content: attr(aria-label); position: absolute; z-index: 8; right: calc(100% + 8px);
    padding: 3px 8px; border-radius: 4px; background: var(--text); color: var(--surface);
    font-size: 12px; white-space: nowrap; pointer-events: none; }

  .pill { display: inline-flex; align-items: center; gap: 6px; color: var(--muted); font-size: 13px; white-space: nowrap; }
  .pill::before { content: ""; width: 8px; height: 8px; border-radius: 50%; background: currentColor; flex: none; }
  .pill.ok { color: var(--ok); }
  .pill.bad { color: var(--bad); }
  .pill.warn { color: var(--warn); }

  header { display: flex; align-items: center; gap: 16px; min-height: 56px; padding: 8px 24px; }
  header h1 { font-size: 16px; font-weight: 650; margin: 0; }
  .spacer { flex: 1; }
  #grid { display: flex; flex-wrap: wrap; gap: 32px 24px; padding: 12px 24px 48px;
    --card-w: 340px; --shot-h: clamp(300px, calc(100vh - 230px), 660px); }
  #grid[data-density="mid"] { --card-w: 264px; --shot-h: 400px; }
  #grid[data-density="many"] { --card-w: 204px; --shot-h: 290px; gap: 28px 20px; }
  .card { display: flex; flex-direction: column; width: var(--card-w); max-width: 100%; padding: 0; border: 0;
    border-radius: 8px; background: transparent; text-align: left; }
  .card.wide { width: calc(var(--card-w) * 2 + 24px); }
  .card .tray { display: block; height: var(--shot-h); padding: 24px; border-radius: 8px;
    background: var(--tray); border: 1px solid transparent; }
  .card:hover:not(.off) .tray { border-color: var(--line-strong); }
  .card .fit { display: grid; place-items: center; height: 100%; container-type: size; }
  .card .shot { display: grid; place-items: center; overflow: hidden; border-radius: 6px;
    width: min(100cqw, calc(100cqh * var(--ar))); aspect-ratio: var(--ar);
    background: var(--surface); box-shadow: 0 0 0 5px var(--bezel), 0 0 0 6px var(--bezel-edge);
    color: var(--muted); font-size: 12px; text-align: center; }
  .card .shot img { display: block; width: 100%; height: 100%; object-fit: contain; }
  .card .pkg, .card .line { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .card .pkg { margin-top: 12px; font-size: 15px; font-weight: 600; }
  .card .line { color: var(--muted); font-size: 12px; line-height: 1.55; }
  .card .mono { font-family: var(--mono); }
  .card .foot { display: flex; align-items: center; gap: 10px; margin-top: 4px; color: var(--muted); font-size: 13px; }
  .card.off { cursor: default; }
  .card.off .shot { background: transparent; box-shadow: 0 0 0 1px var(--line-strong); }
  @media (min-width: 821px) {
    #grid[data-density="one"] { justify-content: center; padding-top: 2vh; }
    #grid[data-density="one"] .card { display: grid; grid-template: 1fr repeat(4, auto) 1fr / var(--card-w) auto;
      column-gap: 48px; width: auto; }
    #grid[data-density="one"] .card.wide { grid-template-columns: calc(var(--card-w) * 1.8) auto; }
    #grid[data-density="one"] .tray { grid-area: 1 / 1 / -1 / 2; }
    #grid[data-density="one"] .card > :not(.tray) { grid-column: 2; max-width: 42ch; }
    #grid[data-density="one"] .foot { grid-row: 3; }
    #grid[data-density="one"] .mono { grid-row: 4; }
    #grid[data-density="one"] .mono + .line { grid-row: 5; }
    #grid[data-density="one"] .pkg { grid-row: 2; margin: 0; font-size: 26px; line-height: 1.25; }
    #grid[data-density="one"] .foot { margin: 6px 0 14px; font-size: 14px; }
    #grid[data-density="one"] .line { font-size: 13px; line-height: 1.8; }
  }
  .empty { display: flex; align-items: center; gap: 56px; width: 100%; max-width: 900px; margin: 10vh auto 0; }
  .empty .outline { width: 170px; aspect-ratio: 9 / 20; flex: none; border: 2px dashed var(--line-strong); border-radius: 14px; }
  .empty h2 { margin: 0 0 8px; font-size: 22px; font-weight: 600; }
  .empty p { margin: 0 0 16px; max-width: 56ch; color: var(--muted); font-size: 15px; }
  .empty .cmdline { display: flex; align-items: center; gap: 12px; padding: 8px 8px 8px 14px; border: 1px solid var(--line);
    border-radius: 6px; background: var(--surface); }
  .empty code { flex: 1; min-width: 0; font: 13px/1.5 var(--mono); overflow-wrap: anywhere; user-select: all; }

  #detail { position: relative; display: flex; flex-direction: column; height: 100vh; height: 100dvh; overflow: hidden; }
  .bar { display: flex; align-items: center; gap: 16px; min-height: 56px; padding: 8px 16px; flex: none;
    background: var(--surface); border-bottom: 1px solid var(--line); }
  #back { padding: 0 12px 0 6px; border-color: transparent; background: transparent; }
  #back:hover { background: var(--hover); }
  .titles { min-width: 0; }
  .titles .big { font-size: 15px; font-weight: 600; line-height: 1.3; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  #dactivity { color: var(--muted); font: 12px/1.4 var(--mono); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .banner { padding: 3px 10px; border: 1px solid var(--warn); border-radius: 4px; color: var(--warn);
    font-size: 12px; font-weight: 600; white-space: nowrap; }
  .actions { display: flex; align-items: center; gap: 8px; flex: none; }
  #btn-annotate { min-height: 36px; padding: 0 14px 0 10px; background: var(--mark); border-color: var(--mark);
    color: var(--mark-ink); font-weight: 600; }
  #btn-annotate:hover:not(:disabled) { background: var(--mark-hover); }
  #btn-annotate.active:not(:disabled) { background: transparent; color: var(--mark-text); border-color: var(--mark-text); }
  #btn-annotate.active:hover:not(:disabled) { background: var(--hover); }
  #btn-annotate:disabled { background: var(--hover); border-color: var(--line); color: var(--muted); }
  #annot-tools { display: flex; align-items: center; gap: 8px; }
  .segment { display: inline-flex; border: 1px solid var(--line-strong); border-radius: 6px; }
  .segment button { display: inline-flex; align-items: center; gap: 5px; min-height: 34px; padding: 0 11px 0 8px;
    border: 0; border-radius: 5px; background: transparent; font-size: 13px; font-weight: 500; }
  .segment button:hover { background: var(--hover); }
  .segment button.active { background: var(--text); color: var(--surface); }

  .stage { flex: 1; min-height: 0; display: grid; grid-template-columns: minmax(0, 1fr) 344px; }
  .stage.panel-hidden { grid-template-columns: minmax(0, 1fr); }
  .viewport { container-type: size; min-width: 0; min-height: 0; padding: 20px 16px 14px; background: var(--tray);
    display: grid; grid-template-columns: 44px auto 44px; grid-template-rows: auto auto;
    place-content: center; align-items: center; gap: 10px 14px; }
  .device { grid-area: 1 / 2; padding: 9px; border-radius: 16px; background: var(--bezel);
    box-shadow: 0 0 0 1px var(--bezel-edge), var(--shadow); }
  .screenwrap { position: relative; aspect-ratio: var(--ar, 1080 / 2400);
    width: min(calc(100cqw - 134px), calc((100cqh - 72px) * var(--ar, 1080 / 2400)), 1200px, calc(1200px * var(--ar, 1080 / 2400)));
    background: #000; touch-action: none; user-select: none; outline: none; cursor: crosshair; }
  .device:has(.screenwrap:focus-visible) { box-shadow: 0 0 0 2px var(--tray), 0 0 0 4px var(--focus); }
  .screenwrap.watchonly { cursor: default; }
  #frame { display: block; width: 100%; height: 100%; object-fit: contain; border-radius: 7px;
    pointer-events: none; -webkit-user-drag: none; user-select: none; }
  .nav { grid-area: 2 / 2; display: flex; justify-content: center; gap: 20px; }
  .nav .tool { width: 56px; }
  .nav .tool:focus-visible::after { right: auto; bottom: calc(100% + 6px); }
  .rail { grid-area: 1 / 3; display: flex; flex-direction: column; gap: 2px; }
  .rail .sep { width: 24px; height: 1px; margin: 8px auto; background: var(--line-strong); }
  #gesture-svg { position: absolute; inset: 0; width: 100%; height: 100%; pointer-events: none; z-index: 2; overflow: hidden; }
  #offline, #annot-screen-msg { position: absolute; padding: 8px 12px; background: #1a1d21; color: #ffd27d; font-size: 13px; line-height: 1.4; }
  #offline { inset: auto 0 0 0; z-index: 4; }
  #annot-screen-msg { inset: 0 0 auto 0; z-index: 6; pointer-events: none; }
  #overlay { position: absolute; inset: 0; pointer-events: none; z-index: 3; overflow: hidden; }
  .touch-dot { position: absolute; width: 26px; height: 26px; margin: -13px 0 0 -13px;
    border: 2px solid #3fb950; background: rgba(63, 185, 80, .18); border-radius: 50%; pointer-events: none; }
  .touch-dot.mirror { border-color: #4f9cf9; background: rgba(79, 156, 249, .18); }
  .pinch-pivot { position: absolute; width: 8px; height: 8px; margin: -4px 0 0 -4px;
    border-radius: 50%; background: #4f9cf9; opacity: .8; pointer-events: none; }
  .trail-fade { transition: opacity .45s ease-out; opacity: 0; }
  .ripple { position: absolute; width: 44px; height: 44px; margin: -22px 0 0 -22px;
    border: 2px solid #4f9cf9; border-radius: 50%; opacity: .95; animation: ripple .9s ease-out forwards; }
  .ripple.panel { border-color: #3fb950; }
  .ripple.bad { border-color: #f85149; }
  @keyframes ripple {
    from { transform: scale(.25); opacity: .95; }
    to { transform: scale(1.6); opacity: 0; }
  }
  .rip-tag { position: absolute; transform: translate(-50%, 26px); padding: 4px 7px; border-radius: 4px;
    background: #1a1d21; color: #e7e9eb; font: 11px/1 var(--mono); white-space: nowrap; animation: fade 1.4s ease-out forwards; }
  @keyframes fade { from { opacity: 1; } to { opacity: 0; } }
  #mirror-dom { position: absolute; z-index: 1; pointer-events: none; overflow: hidden; }
  .raydo-mirror-node { position: absolute; background: transparent; border: 0; margin: 0; padding: 0;
    box-sizing: border-box; pointer-events: auto; cursor: inherit; }

  .screenwrap.annotating { cursor: crosshair; }
  .screenwrap.annotating.tool-pick { cursor: pointer; }
  #annot-layer { position: absolute; inset: 0; pointer-events: none; z-index: 5; overflow: hidden; }
  #annot-svg { position: absolute; inset: 0; width: 100%; height: 100%; pointer-events: none; overflow: hidden; }
  .annot-hover-box { position: absolute; border: 2px solid #2f7fe0; background: rgba(47, 127, 224, .14); pointer-events: none; }
  .annot-hover-label { position: absolute; max-width: min(360px, 90%); padding: 3px 7px; border-radius: 4px;
    background: #1a1d21; color: #e7e9eb; font: 11px/1.35 var(--mono); white-space: nowrap;
    overflow: hidden; text-overflow: ellipsis; pointer-events: none; }
  .annot-draft-box { position: absolute; border: 2px dashed #ff6b4a; background: rgba(255, 107, 74, .16); pointer-events: none; }
  .annot-pin-box { position: absolute; border: 2px solid #ff6b4a; background: rgba(255, 107, 74, .08); pointer-events: none; }
  .annot-pin-badge { position: absolute; min-width: 24px; height: 22px; padding: 0 6px; border-radius: 4px;
    background: #ff6b4a; color: #1f0a04; font: 700 12px/22px var(--sans); text-align: center;
    pointer-events: none; transform: translate(-6px, -8px); }
  #annot-popover { position: absolute; z-index: 9; width: min(300px, calc(100vw - 16px)); padding: 12px;
    border: 1px solid var(--line-strong); border-radius: 8px; background: var(--surface); box-shadow: var(--shadow);
    cursor: default; user-select: text; }
  .annot-pop-target { margin-bottom: 8px; color: var(--muted); font: 12px/1.4 var(--mono);
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  #annot-comment { display: block; width: 100%; min-height: 76px; resize: vertical; padding: 8px 10px;
    border: 1px solid var(--line-strong); border-radius: 6px; background: var(--bg); font-size: 14px; line-height: 1.4; }
  .annot-pop-err { margin-top: 8px; color: var(--bad); font-size: 13px; line-height: 1.4; overflow-wrap: anywhere; }
  .annot-pop-actions { display: flex; flex-wrap: wrap; gap: 8px; justify-content: flex-end; margin-top: 10px; }

  aside { display: flex; flex-direction: column; min-width: 0; min-height: 0; background: var(--surface); border-left: 1px solid var(--line); }
  .aside-tabs { display: flex; gap: 20px; padding: 0 16px; border-bottom: 1px solid var(--line); flex: none; }
  .aside-tab { min-height: 44px; padding: 2px 0 0; border: 0; border-bottom: 2px solid transparent; background: transparent;
    color: var(--muted); font-size: 14px; font-weight: 600; }
  .aside-tab:hover { color: var(--text); }
  .aside-tab.active { color: var(--text); border-bottom-color: var(--text); }
  #pane-activity, #pane-annotations { display: flex; flex-direction: column; flex: 1; min-height: 0; }
  #events { flex: 1; min-height: 0; margin: 0; padding: 0 16px 16px; list-style: none; overflow-y: auto; }
  #events:empty::before { content: "Nothing has happened yet. What the agent does, and what you do, appears here.";
    display: block; padding: 16px 0; color: var(--muted); }
  #events li { display: grid; grid-template-columns: 50px minmax(0, 1fr) auto; gap: 0 8px; align-items: baseline;
    padding: 9px 0; border-bottom: 1px solid var(--line); font-size: 13px; }
  #events .src { color: var(--muted); font-weight: 600; }
  #events .src.agent { color: var(--agent); }
  #events .src.panel { color: var(--person); }
  #events .what { min-width: 0; overflow-wrap: anywhere; }
  #events .cmd { font-weight: 600; }
  #events .st { margin-left: 8px; font-size: 12px; }
  #events .st.ok { color: var(--ok); }
  #events .st.bad { color: var(--bad); font-weight: 600; }
  #events .t { color: var(--muted); font-size: 12px; font-variant-numeric: tabular-nums; }
  #events .txt { display: block; color: var(--muted); font-size: 12px; line-height: 1.5; }
  .facts { display: flex; align-items: center; gap: 12px; flex: none; min-height: 36px; padding: 6px 16px;
    border-top: 1px solid var(--line); color: var(--muted); font-size: 12px; }
  #dsub { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .facts .pill { font-size: 12px; }
  #annot-bar { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; flex: none; padding: 12px 16px; }
  .annot-filter { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; color: var(--muted); font-size: 13px; cursor: pointer; }
  #annot-panel-msg { margin: 0; padding: 0 16px 12px; }
  .annot-empty { padding: 4px 16px; color: var(--muted); }
  #annot-list { flex: 1; min-height: 0; margin: 0; padding: 0 16px 16px; list-style: none; overflow-y: auto; }
  .annot-item { padding: 12px 0; border-top: 1px solid var(--line); font-size: 13px; }
  .annot-item-head { display: flex; align-items: center; gap: 8px; margin-bottom: 6px; }
  .annot-num { min-width: 24px; padding: 0 6px; border-radius: 4px; background: var(--mark); color: var(--mark-ink);
    font: 700 12px/20px var(--sans); text-align: center; }
  .annot-item.resolved .annot-num { background: var(--press); color: var(--text); }
  .annot-tag { color: var(--muted); font-size: 12px; }
  .annot-tag.ok { color: var(--ok); }
  .annot-act { flex: 1; min-width: 0; color: var(--muted); font-size: 12px; text-align: right;
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .annot-comment { margin-bottom: 6px; font-size: 14px; white-space: pre-wrap; overflow-wrap: anywhere; }
  .annot-view, .annot-shot { margin-bottom: 6px; color: var(--muted); font: 11px/1.5 var(--mono); overflow-wrap: anywhere; }
  .annot-shot { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .annot-item-actions { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 8px; }

  .url-pop, #help-pop { position: absolute; z-index: 20; border: 1px solid var(--line-strong); border-radius: 8px;
    background: var(--surface); box-shadow: var(--shadow); }
  .url-pop { top: 68px; left: calc((100% - 344px) / 2); transform: translateX(-50%); width: min(580px, calc(100% - 360px)); padding: 10px; }
  #detail.panel-hidden .url-pop { left: 50%; width: min(580px, calc(100% - 24px)); }
  .url-pop form { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .url-pop input { flex: 1; min-width: 160px; min-height: 32px; padding: 0 10px; border: 1px solid var(--line-strong);
    border-radius: 6px; background: var(--bg); font: 13px var(--mono); }
  .url-status { flex-basis: 100%; color: var(--muted); font-size: 13px; overflow-wrap: anywhere; }
  .url-status.ok { color: var(--ok); }
  .url-status.bad { color: var(--bad); }
  #help-pop { top: 62px; right: 12px; width: min(360px, calc(100% - 24px)); padding: 16px; }
  #help-pop h2 { margin: 0 0 10px; font-size: 14px; }
  #help-pop dl { display: grid; grid-template-columns: auto 1fr; gap: 6px 16px; margin: 0; font-size: 13px; }
  #help-pop dt { font-weight: 600; }
  #help-pop dd { margin: 0; color: var(--muted); }
  #help-pop p { margin: 12px 0 0; color: var(--muted); font-size: 13px; }

  #cap-tray { position: fixed; left: 16px; bottom: 16px; z-index: 30; display: flex; flex-direction: column; gap: 10px;
    width: min(340px, calc(100vw - 32px)); pointer-events: none; }
  .cap-card { pointer-events: auto; padding: 14px; border: 1px solid var(--line-strong); border-radius: 8px;
    background: var(--surface); box-shadow: var(--shadow); animation: cap-in .18s ease-out; }
  @keyframes cap-in { from { opacity: 0; transform: translateY(8px); } to { opacity: 1; transform: none; } }
  .cap-head { display: grid; grid-template-columns: 1fr auto; gap: 2px 8px; }
  .cap-badge { color: var(--warn); font-size: 12px; font-weight: 600; }
  .cap-badge::first-letter { text-transform: uppercase; }
  .cap-card.info .cap-badge { color: var(--agent); }
  .cap-title { grid-column: 1; font-size: 15px; font-weight: 600; }
  .cap-x { grid-area: 1 / 2 / span 2; align-self: start; width: 28px; height: 28px; padding: 0; border: 0; border-radius: 6px;
    background: transparent; color: var(--muted); font-size: 18px; line-height: 1; }
  .cap-x:hover { background: var(--hover); color: var(--text); }
  .cap-msg { margin: 8px 0; font-size: 13px; }
  .cap-req { margin-bottom: 12px; padding: 6px 8px; border-radius: 4px; background: var(--bg); color: var(--muted);
    font: 12px/1.4 var(--mono); overflow-wrap: anywhere; }
  .cap-actions { display: flex; flex-wrap: wrap; gap: 8px; }
  .cap-status { margin-top: 8px; color: var(--muted); font-size: 13px; }
  .cap-status.ok { color: var(--ok); }
  .cap-status.bad { color: var(--bad); }

  body.watching > header { display: none; }
  @media (max-width: 1080px) {
    .stage { grid-template-columns: minmax(0, 1fr) 300px; }
    .url-pop { left: calc((100% - 300px) / 2); width: calc(100% - 320px); }
    .actions .label-wide { display: none; }
  }
  @media (max-width: 820px) {
    #detail { overflow-y: auto; }
    .bar { position: sticky; top: 0; z-index: 12; flex-wrap: wrap; gap: 6px 10px; padding: 8px 12px; }
    .titles { flex: 1; min-width: 150px; }
    #back .label-wide { display: none; }
    #back { padding: 0 6px; }
    .bar .spacer { display: none; }
    .stage { flex: none; grid-template-columns: minmax(0, 1fr); }
    .stage.panel-hidden { flex: 1; min-height: 0; }
    .stage.panel-hidden .viewport { height: 100%; }
    .viewport { height: calc(100dvh - 116px); min-height: 340px; padding: 14px 12px 8px;
      grid-template-columns: auto; gap: 6px; justify-items: center; }
    .device { grid-area: 1 / 1; }
    .nav { grid-area: 2 / 1; }
    .rail { grid-area: 3 / 1; flex-direction: row; align-items: center; }
    .rail .sep { width: 1px; height: 20px; margin: 0 5px; }
    .rail .tool:focus-visible::after { right: auto; bottom: calc(100% + 6px); }
    .screenwrap { width: min(calc(100cqw - 18px), calc((100cqh - 110px) * var(--ar, 1080 / 2400))); }
    aside { height: 420px; border-left: 0; border-top: 1px solid var(--line); }
    .url-pop { left: 12px; right: 12px; width: auto; transform: none; }
    header, #grid { padding-left: 16px; padding-right: 16px; }
  }
  @media (max-width: 560px) {
    #grid { --card-w: 100% !important; }
    #grid[data-density] { --card-w: 100%; }
    .card.wide { width: 100%; --shot-h: 230px; }
    .empty .outline { display: none; }
    .rail .tool { width: 36px; }
    .bar .actions { display: contents; }
    .titles { min-width: 90px; }
    #btn-panel, #btn-help, #theme-detail { width: 32px; }
    #annot-tools { order: 1; }
    #btn-annotate { order: 2; flex: 1; }
    .bar::after { content: ""; order: 0; flex-basis: 100%; }
    #annot-tools .icon { display: none; }
    .segment button { padding: 0 10px; }
  }
  @media (prefers-reduced-motion: reduce) {
    *, *::before, *::after { animation-duration: .01ms !important; transition-duration: .01ms !important; }
    .ripple { transform: none; animation: none; }
    .rip-tag { animation: none; }
  }
</style>
</head>
<body>
<svg hidden aria-hidden="true">
  <symbol id="i-left" viewBox="0 0 24 24"><path d="M14.5 6 8.5 12l6 6"/></symbol>
  <symbol id="i-back" viewBox="0 0 24 24"><path d="M16.5 5.5v13L6 12z"/></symbol>
  <symbol id="i-home" viewBox="0 0 24 24"><circle cx="12" cy="12" r="6.5"/></symbol>
  <symbol id="i-recents" viewBox="0 0 24 24"><rect x="6" y="6" width="12" height="12" rx="1.5"/></symbol>
  <symbol id="i-rotate" viewBox="0 0 24 24"><path d="M19.5 12a7.5 7.5 0 1 1-2.4-5.5M19.5 3.5v4h-4"/></symbol>
  <symbol id="i-vol-up" viewBox="0 0 24 24"><path d="M4 9.7v4.6h3l4.5 3.7V6L7 9.7zM18 9v6M15 12h6"/></symbol>
  <symbol id="i-vol-down" viewBox="0 0 24 24"><path d="M4 9.7v4.6h3l4.5 3.7V6L7 9.7zM15 12h6"/></symbol>
  <symbol id="i-power" viewBox="0 0 24 24"><path d="M12 4v8M7.8 6.8a7 7 0 1 0 8.4 0"/></symbol>
  <symbol id="i-link" viewBox="0 0 24 24"><path d="M10 14a4 4 0 0 0 5.7 0l3-3A4 4 0 0 0 13 5.3l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/></symbol>
  <symbol id="i-pinch" viewBox="0 0 24 24"><path d="M13.5 10.5 19 5M19 9.5V5h-4.5M10.5 13.5 5 19M5 14.5V19h4.5"/></symbol>
  <symbol id="i-shot" viewBox="0 0 24 24"><path d="M4.5 8.5h3L9 6h6l1.5 2.5h3v10h-15z"/><circle cx="12" cy="13" r="3"/></symbol>
  <symbol id="i-mark" viewBox="0 0 24 24"><path d="M5 19l1-4L16 5l3 3L9 18zM13.5 7.5l3 3"/></symbol>
  <symbol id="i-pick" viewBox="0 0 24 24"><path d="M6 4.5l12.5 7-5.5 1.5-2.5 5.5z"/></symbol>
  <symbol id="i-box" viewBox="0 0 24 24"><rect x="5" y="6.5" width="14" height="11" stroke-dasharray="3 2.6"/></symbol>
  <symbol id="i-draw" viewBox="0 0 24 24"><path d="M4 15c3-8 6-8 6-3s3 5 5 1 3-5 5-4"/></symbol>
  <symbol id="i-panel" viewBox="0 0 24 24"><rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M14.5 4.5v15"/></symbol>
  <symbol id="i-help" viewBox="0 0 24 24"><path d="M9 9.2a3 3 0 1 1 4.3 2.7c-.9.5-1.3 1-1.3 2.1M12 17.5v.1"/><circle cx="12" cy="12" r="8.5"/></symbol>
  <symbol id="i-system" viewBox="0 0 24 24"><circle cx="12" cy="12" r="7.5"/><path d="M12 4.5a7.5 7.5 0 0 1 0 15z" fill="currentColor"/></symbol>
  <symbol id="i-light" viewBox="0 0 24 24"><circle cx="12" cy="12" r="3.7"/><path d="M12 3.5v2M12 18.5v2M3.5 12h2M18.5 12h2M6 6l1.4 1.4M16.6 16.6 18 18M18 6l-1.4 1.4M7.4 16.6 6 18"/></symbol>
  <symbol id="i-dark" viewBox="0 0 24 24"><path d="M19 14.5A7.5 7.5 0 0 1 9.5 5a7.5 7.5 0 1 0 9.5 9.5z"/></symbol>
</svg>
<header>
  <h1>Raydo live view</h1>
  <span class="pill" id="status" role="status">connecting…</span>
  <span class="spacer"></span>
  <button class="tool" id="theme-list" type="button"><svg class="icon"><use href="#i-system"/></svg></button>
</header>
<main id="grid"></main>
<section id="detail" hidden>
  <div class="bar">
    <button id="back" class="btn" type="button" aria-label="All sessions" title="All sessions"><svg class="icon"><use href="#i-left"/></svg><span class="label-wide">Sessions</span></button>
    <div class="titles">
      <div class="big" id="dtitle">session</div>
      <div id="dactivity" title="Android activity on screen">-</div>
    </div>
    <span class="pill" id="dstate" role="status">stream</span>
    <span class="banner" id="verify-banner" hidden>watch-only: verify run</span>
    <span class="spacer"></span>
    <div class="actions">
      <span id="annot-tools" hidden>
        <span class="segment" role="group" aria-label="Annotation tool">
          <button id="btn-annot-pick" type="button" class="active" aria-pressed="true" title="Click an Android view to annotate"><svg class="icon"><use href="#i-pick"/></svg>Pick</button>
          <button id="btn-annot-box" type="button" aria-pressed="false" title="Drag a bounding box to annotate"><svg class="icon"><use href="#i-box"/></svg>Box</button>
          <button id="btn-annot-draw" type="button" aria-pressed="false" title="Draw a freehand highlight to annotate"><svg class="icon"><use href="#i-draw"/></svg>Draw</button>
        </span>
        <button id="btn-annot-copy" class="btn" type="button" title="Copy all open annotations for your coding agent">Copy for Agent</button>
      </span>
      <button id="btn-annotate" class="btn" type="button" aria-pressed="false" title="Inspect Android views and draw visual annotations"><svg class="icon"><use href="#i-mark"/></svg><span id="annotate-label">Annotate</span></button>
      <button id="btn-panel" class="tool" type="button" aria-expanded="false" aria-controls="side-panel" aria-label="Show activity panel" title="Show activity panel"><svg class="icon"><use href="#i-panel"/></svg></button>
      <button id="btn-help" class="tool" type="button" aria-expanded="false" aria-controls="help-pop" aria-label="Gestures and keys" title="Gestures and keys"><svg class="icon"><use href="#i-help"/></svg></button>
      <button class="tool" id="theme-detail" type="button"><svg class="icon"><use href="#i-system"/></svg></button>
    </div>
  </div>
  <div id="help-pop" role="region" aria-label="Gestures and keys" hidden>
    <h2>Gestures and keys</h2>
    <dl>
      <dt>Click</dt><dd>Tap</dd>
      <dt>Drag</dt><dd>Swipe or fling</dd>
      <dt>Hold</dt><dd>Long-press</dd>
      <dt>Wheel</dt><dd>Scroll</dd>
      <dt>Alt + drag</dt><dd>Pinch around the centre</dd>
      <dt>Ctrl + wheel</dt><dd>Pinch at the pointer</dd>
      <dt>Type, Ctrl + V</dt><dd>Enter text in the app</dd>
      <dt>Escape</dt><dd>Android Back</dd>
    </dl>
    <p>Verify runs are watch-only: they accept no input.</p>
  </div>
  <div id="open-url-pop" class="url-pop" hidden>
    <form id="open-url-form">
      <input id="open-url-input" type="text" placeholder="myapp://path or https://example.com/..." autocomplete="off" spellcheck="false" aria-label="Deep link URL">
      <button id="open-url-go" class="btn primary" type="submit">Open</button>
      <button id="open-url-close" class="btn" type="button">Close</button>
      <span id="open-url-status" class="url-status" role="status" hidden></span>
    </form>
  </div>
  <div id="stage" class="stage panel-hidden">
    <div class="viewport">
      <div class="device">
        <div class="screenwrap" id="screenwrap" tabindex="0">
          <canvas id="frame" width="0" height="0" aria-label="live screen"></canvas>
          <div id="mirror-dom" aria-label="Android UI hierarchy mirror"></div>
          <svg id="gesture-svg" aria-hidden="true"></svg>
          <div id="overlay"></div>
          <div id="annot-layer" aria-hidden="true"><svg id="annot-svg" aria-hidden="true"></svg></div>
          <div id="annot-popover" hidden>
            <div class="annot-pop-target" id="annot-pop-target"></div>
            <textarea id="annot-comment" rows="3" aria-label="Annotation comment" placeholder="What should change? Enter adds, Esc cancels."></textarea>
            <div class="annot-pop-err" id="annot-pop-err" role="alert" hidden></div>
            <div class="annot-pop-actions">
              <button id="annot-cancel" class="btn" type="button">Cancel</button>
              <button id="annot-submit-no-shot" class="btn" type="button" hidden>Save without screenshot</button>
              <button id="annot-submit" class="btn primary" type="button">Add</button>
            </div>
          </div>
          <div id="annot-screen-msg" role="status" hidden></div>
          <div id="offline" hidden>stream offline · reconnecting…</div>
        </div>
      </div>
      <div class="nav" role="group" aria-label="Android navigation">
        <button id="btn-back" class="tool" type="button" aria-label="Back" title="Back (Escape)"><svg class="icon"><use href="#i-back"/></svg></button>
        <button id="btn-home" class="tool" type="button" aria-label="Home" title="Home"><svg class="icon"><use href="#i-home"/></svg></button>
        <button id="btn-recents" class="tool" type="button" aria-label="Recents" title="Recents"><svg class="icon"><use href="#i-recents"/></svg></button>
      </div>
      <div class="rail" role="group" aria-label="Device controls">
        <button id="btn-vol-up" class="tool" type="button" aria-label="Volume up" title="Volume up"><svg class="icon"><use href="#i-vol-up"/></svg></button>
        <button id="btn-vol-down" class="tool" type="button" aria-label="Volume down" title="Volume down"><svg class="icon"><use href="#i-vol-down"/></svg></button>
        <button id="btn-power" class="tool" type="button" aria-label="Power key" title="Send KEYCODE_POWER key event"><svg class="icon"><use href="#i-power"/></svg></button>
        <span class="sep" aria-hidden="true"></span>
        <button id="btn-rotate" class="tool" type="button" aria-label="Rotate" title="Rotate 90°"><svg class="icon"><use href="#i-rotate"/></svg></button>
        <button id="btn-pinch" class="tool" type="button" aria-label="Pinch mode" aria-pressed="false" title="Two-finger pinch mode (or Alt + drag, or Ctrl + wheel)"><svg class="icon"><use href="#i-pinch"/></svg></button>
        <button id="btn-open-url" class="tool" type="button" aria-label="Open URL" aria-expanded="false" title="Open deep link URL"><svg class="icon"><use href="#i-link"/></svg></button>
        <span class="sep" aria-hidden="true"></span>
        <button id="btn-shot" class="tool" type="button" aria-label="Save screenshot" title="Save PNG screenshot" disabled><svg class="icon"><use href="#i-shot"/></svg></button>
      </div>
    </div>
    <aside id="side-panel" hidden>
      <div class="aside-tabs" role="tablist">
        <button id="tab-activity" class="aside-tab active" type="button" role="tab" aria-selected="true" aria-controls="pane-activity">Activity</button>
        <button id="tab-annotations" class="aside-tab" type="button" role="tab" aria-selected="false" aria-controls="pane-annotations">Annotations (0)</button>
      </div>
      <div id="pane-activity" role="tabpanel" aria-labelledby="tab-activity">
        <ol id="events" reversed aria-label="agent &amp; human activity"></ol>
      </div>
      <div id="pane-annotations" role="tabpanel" aria-labelledby="tab-annotations" hidden>
        <div id="annot-bar">
          <button id="btn-annot-copy-all" type="button" class="btn small primary">Copy All for Agent</button>
          <button id="btn-annot-clear" type="button" class="btn small danger">Clear</button>
          <label class="annot-filter"><input id="annot-show-resolved" type="checkbox"> Resolved</label>
        </div>
        <div id="annot-panel-msg" class="annot-pop-err" role="status" hidden></div>
        <div id="annot-empty" class="annot-empty">No open annotations yet. Click Annotate to pick a view, draw a box, or sketch on the screen.</div>
        <ol id="annot-list"></ol>
      </div>
      <div class="facts">
        <span id="dsub"></span>
        <span class="pill" id="dinput" title="Input to the app">idle</span>
      </div>
    </aside>
  </div>
  <div id="cap-tray" aria-live="polite"></div>
</section>
<script>
"use strict";
const token = new URLSearchParams(location.search).get("t") || "";
const auth = (path) => path + (path.includes("?") ? "&" : "?") + "t=" + encodeURIComponent(token);
const $ = (id) => document.getElementById(id);
const grid = $("grid"), detail = $("detail"), statusPill = $("status");
const frame = $("frame"), frameCtx = frame.getContext("2d"), screenWrap = $("screenwrap"), mirrorDom = $("mirror-dom"), gestureSvg = $("gesture-svg"), overlay = $("overlay"), annotLayer = $("annot-layer"), annotSvg = $("annot-svg"), annotPopover = $("annot-popover"), annotPopTarget = $("annot-pop-target"), annotComment = $("annot-comment"), annotPopErr = $("annot-pop-err"), annotSubmit = $("annot-submit"), annotSubmitNoShot = $("annot-submit-no-shot"), annotCancel = $("annot-cancel"), annotPanelMsg = $("annot-panel-msg"), annotScreenMsg = $("annot-screen-msg"), eventsList = $("events"), capTray = $("cap-tray");
const btnBack = $("btn-back"), btnHome = $("btn-home"), btnRecents = $("btn-recents"), btnRotate = $("btn-rotate");
const btnVolDown = $("btn-vol-down"), btnVolUp = $("btn-vol-up"), btnPower = $("btn-power"), btnOpenUrl = $("btn-open-url"), btnPinch = $("btn-pinch"), btnShot = $("btn-shot");
const openUrlPop = $("open-url-pop"), openUrlForm = $("open-url-form"), openUrlInput = $("open-url-input"), openUrlGo = $("open-url-go"), openUrlClose = $("open-url-close"), openUrlStatus = $("open-url-status");
const btnAnnotate = $("btn-annotate"), annotTools = $("annot-tools"), btnAnnotPick = $("btn-annot-pick"), btnAnnotBox = $("btn-annot-box"), btnAnnotDraw = $("btn-annot-draw"), btnAnnotCopy = $("btn-annot-copy");
const tabActivity = $("tab-activity"), tabAnnotations = $("tab-annotations"), paneActivity = $("pane-activity"), paneAnnotations = $("pane-annotations");
const btnAnnotCopyAll = $("btn-annot-copy-all"), btnAnnotClear = $("btn-annot-clear"), annotShowResolved = $("annot-show-resolved"), annotEmpty = $("annot-empty"), annotList = $("annot-list");
const verifyBanner = $("verify-banner"), dinput = $("dinput"), annotateLabel = $("annotate-label");
const btnHelp = $("btn-help"), helpPop = $("help-pop"), themeButtons = [$("theme-list"), $("theme-detail")];
const stageEl = $("stage"), sidePanel = $("side-panel"), btnPanel = $("btn-panel");
const THUMB_REFRESH_MS = 10000;
const START_COMMAND = "raydo launch --engine art --keep path/to/app.apk";
const EVENT_LABELS = {
  tap: "Tap", drag: "Drag", scroll: "Scroll", swipe: "Swipe", pinch: "Pinch", "long-press": "Long-press",
  key: "Key", text: "Type text", tree: "Read UI tree", screenshot: "Screenshot", rotate: "Rotate",
  open_url: "Open URL", pick_file: "Pick file", capability: "Capability", activity: "Screen changed",
  session: "Session", launch: "Launch", reset: "Reset", close: "Close", paste: "Paste", "touch cancel": "Touch cancelled",
};
const EVENT_SOURCES = { agent: "Agent", panel: "Person", raydo: "Raydo", app: "App" };
const MAX_PICKER_BYTES = 25 * 1024 * 1024;
const SVG_NS = "http://www.w3.org/2000/svg";
const MAX_ANNOTATION_PNG_BYTES = 4 * 1024 * 1024;
const ANNOT_REFRESH_FAILED = "Could not refresh the list, so its current state is unknown.";
const capabilityCards = new Map();
// prompt_seq of capability actions sent (or queued) but not yet answered.
const pendingCapabilities = new Set();

let sessions = [];
let current = null;
let detailView = 0;
let currentGuestGen = null;
let source = null;       // EventSource
let display = { w: 0, h: 0 };
let frameSize = { w: 0, h: 0 };
let lastFrameSeq = 0;
let lastFrameGeneration = 0;
let pendingRotate = null;
let currentRotation = 0;
let pollTimer = null;
let streamAbort = null;
let frameGeneration = 0;
let sessionEnded = false;
let sessionEverConnected = false;
let disconnectedPolls = 0;
let hasPolledSessions = false;

function afterLoad(fn) {
  if (document.readyState === "complete") fn();
  else window.addEventListener("load", fn, { once: true });
}

let ws = null;
let wsQueue = [];
const activePointers = new Map();
const heldGuestKeys = new Set();
let pinchMode = false;
let panelTouchState = { active: 0, maxPointers: 0, startX: 0, startY: 0, startTs: 0, gesture: null };

let mirrorNodes = [];
const mirrorElByKey = new Map();
let mirrorMeta = { activity: "", package: "", display: { w: 0, h: 0 } };
let mirrorTreeValid = false;
let mirrorFetchTimer = null;
let mirrorFetchDeadline = 0;
let mirrorFetchCtrl = null;
let mirrorFetchGen = 0;
let mirrorFetchPending = false;
let mirrorGeneration = 0;
let lastTreeFrameSeq = -1;
let screenEpoch = 0;
let liveActivity = "";
let activityFromStream = false; // liveActivity came from the event stream, with no gap since

let annotMode = false;
let annotTool = "pick"; // "pick" | "box" | "draw"
let annotItems = [];
let annotOpenCount = 0;
let annotShowResolvedFlag = false;
let asideTab = "activity"; // "activity" | "annotations"
let panelOpen = false;
let hoveredMirrorNode = null;
let annotDraft = null;
let annotPending = null;
let annotSubmittingDraftId = null;
let nextAnnotDraftId = 1;
let annotGeneration = 0;
let annotListSeq = 0; // newest list GET issued; older replies are dropped
let annotListLatest = null; // promise of that newest GET
let annotRevision = 0; // bumped when a mutation reply changes annotItems
let annotListAbort = null; // aborts the newest list GET once a newer one replaces it
let annotUnverifiedSeq = null; // set by a Clear: no copying until a list GET newer than this applies
let annotClearCount = 0; // Clears sent
let annotClearsPending = 0;
// id -> newest list GET issued when that item's state became uncertain; only a
// newer applied list makes it copyable again.
const annotUnverifiedItems = new Map();
// Ids known to be removed (ids are never reused within a guest).
const annotRemovedIds = new Set();
let annotListApplied = 0; // list snapshots applied

const KEY_MAP = {
  Backspace: "KEYCODE_DEL",
  Delete: "KEYCODE_FORWARD_DEL",
  Enter: "KEYCODE_ENTER",
  Escape: "KEYCODE_BACK",
  ArrowUp: "KEYCODE_DPAD_UP",
  ArrowDown: "KEYCODE_DPAD_DOWN",
  ArrowLeft: "KEYCODE_DPAD_LEFT",
  ArrowRight: "KEYCODE_DPAD_RIGHT",
  Home: "KEYCODE_MOVE_HOME",
  End: "KEYCODE_MOVE_END",
  PageUp: "KEYCODE_PAGE_UP",
  PageDown: "KEYCODE_PAGE_DOWN",
};

const KEY_NAMES = {
  3: "Home",
  4: "Back",
  19: "Up",
  20: "Down",
  21: "Left",
  22: "Right",
  24: "Vol+",
  25: "Vol−",
  26: "Power",
  29: "A",
  66: "Enter",
  67: "Del",
  112: "FwdDel",
  187: "Recents",
};

function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
}

/// The name a person gave the session, else the app's name. The daemon's default
/// name repeats the app name and the session id, which the page shows elsewhere.
function sessionTitle(s) {
  const label = s.app_label || s.package || "session";
  if (!s.device_name || s.device_name.endsWith(" · " + s.session_id)) return label;
  return s.device_name;
}

function icon(name) {
  const node = svgEl("svg", { class: "icon", "aria-hidden": "true" });
  node.appendChild(svgEl("use", { href: "#i-" + name }));
  return node;
}

function readTheme() {
  try {
    const saved = localStorage.getItem("raydo-view-theme");
    if (saved === "light" || saved === "dark") return saved;
  } catch (_) {}
  return "system";
}

function applyTheme(theme) {
  if (document.documentElement) document.documentElement.setAttribute("data-theme", theme);
  for (const btn of themeButtons) {
    btn.textContent = "";
    btn.appendChild(icon(theme));
    btn.title = "Theme: " + theme;
    btn.setAttribute("aria-label", "Theme: " + theme);
  }
}

function age(ms) {
  if (!(ms > 0)) return "-";
  const s = Math.floor(ms / 1000);
  if (s < 60) return s + "s";
  const m = Math.floor(s / 60);
  if (m < 60) return m + "m" + String(s % 60).padStart(2, "0") + "s";
  return Math.floor(m / 60) + "h" + String(m % 60).padStart(2, "0") + "m";
}

function clientLabel(s) {
  const c = s.client || {};
  const name = c.name || "-";
  return c.version ? name + " " + c.version : name;
}

function projectName(path) {
  if (!path) return "-";
  const parts = String(path).split("/").filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

function readPanelOpen() {
  try {
    return localStorage.getItem("raydo-view-panel") === "open";
  } catch (_) {
    return false;
  }
}

function applyPanelUi() {
  if (sidePanel) sidePanel.hidden = !panelOpen;
  if (stageEl) stageEl.classList.toggle("panel-hidden", !panelOpen);
  if (detail) detail.classList.toggle("panel-hidden", !panelOpen);
  if (btnPanel) {
    btnPanel.setAttribute("aria-expanded", String(panelOpen));
    btnPanel.classList.toggle("active", panelOpen);
    const label = panelOpen
      ? "Hide activity panel"
      : (annotOpenCount > 0 ? "Show activity panel (" + annotOpenCount + " open annotations)" : "Show activity panel");
    btnPanel.title = label;
    btnPanel.setAttribute("aria-label", label);
  }
}

function setPanelOpen(open, persist) {
  panelOpen = !!open;
  applyPanelUi();
  if (persist !== false) {
    try { localStorage.setItem("raydo-view-panel", panelOpen ? "open" : "closed"); } catch (_) {}
  }
  if (current && !detail.hidden) positionMirrorDom();
}

function canAnnotateSession(s) {
  if (!s) return false;
  if (typeof s.can_annotate === "boolean") return s.can_annotate;
  return !s.watch_only;
}

function canReadTree(s) {
  if (!s) return false;
  if (typeof s.has_tree === "boolean") return s.has_tree;
  return canAnnotateSession(s);
}

function applyToolbarUi() {
  const isWatchOnly = !!(current && current.watch_only);
  const canAnnot = canAnnotateSession(current);
  const noLauncher = !!(current && current.has_home === false);
  const inputBlocked = isWatchOnly || sessionEnded;
  verifyBanner.hidden = !isWatchOnly;
  screenWrap.classList.toggle("watchonly", isWatchOnly);

  btnBack.disabled = inputBlocked;
  btnBack.title = isWatchOnly ? "watch-only: verify run" : "Back (Escape)";

  btnHome.disabled = inputBlocked || noLauncher;
  btnHome.title = isWatchOnly
    ? "watch-only: verify run"
    : (noLauncher ? "no launcher in this session" : "Home");

  btnRecents.disabled = inputBlocked;
  btnRecents.title = isWatchOnly ? "watch-only: verify run" : "Recents";

  const rotatePending = isRotationPending();
  btnRotate.disabled = inputBlocked || rotatePending;
  btnRotate.title = isWatchOnly
    ? "watch-only: verify run"
    : (rotatePending ? "Waiting for rotated frame…" : "Rotate 90°");

  btnVolDown.disabled = inputBlocked;
  btnVolDown.title = isWatchOnly ? "watch-only: verify run" : "Volume down";

  btnVolUp.disabled = inputBlocked;
  btnVolUp.title = isWatchOnly ? "watch-only: verify run" : "Volume up";

  btnPower.disabled = inputBlocked;
  btnPower.title = isWatchOnly ? "watch-only: verify run" : "Send KEYCODE_POWER key event";

  if (btnOpenUrl) {
    btnOpenUrl.disabled = inputBlocked;
    btnOpenUrl.title = isWatchOnly ? "watch-only: verify run" : "Open deep link URL";
  }
  if (inputBlocked && openUrlPop && !openUrlPop.hidden) {
    openUrlPop.hidden = true;
    if (btnOpenUrl) btnOpenUrl.setAttribute("aria-expanded", "false");
  }

  if (inputBlocked && pinchMode) {
    pinchMode = false;
  }
  btnPinch.disabled = inputBlocked;
  btnPinch.classList.toggle("active", pinchMode);
  btnPinch.setAttribute("aria-pressed", String(pinchMode));
  btnPinch.title = isWatchOnly
    ? "watch-only: verify run"
    : "Two-finger pinch mode (or Alt + drag, or Ctrl + wheel)";

  btnShot.disabled = !hasDecodedFrame();

  if ((sessionEnded || !canAnnot) && annotMode) {
    annotMode = false;
    annotDraft = null;
    hoveredMirrorNode = null;
    closeAnnotPopover();
  }
  const annotDisabled = !current || sessionEnded || !canAnnot;
  btnAnnotate.disabled = annotDisabled;
  btnAnnotate.classList.toggle("active", annotMode);
  btnAnnotate.setAttribute("aria-pressed", String(annotMode));
  btnAnnotate.title = !canAnnot
    ? "Annotations require an interactive raydo serve session"
    : "Inspect Android views and draw visual annotations";
  annotateLabel.textContent = (annotMode ? "Stop annotating" : "Annotate")
    + (annotOpenCount > 0 ? " (" + annotOpenCount + ")" : "");
  annotTools.hidden = !annotMode;
  btnAnnotPick.classList.toggle("active", annotTool === "pick");
  btnAnnotPick.setAttribute("aria-pressed", String(annotTool === "pick"));
  btnAnnotBox.classList.toggle("active", annotTool === "box");
  btnAnnotBox.setAttribute("aria-pressed", String(annotTool === "box"));
  btnAnnotDraw.classList.toggle("active", annotTool === "draw");
  btnAnnotDraw.setAttribute("aria-pressed", String(annotTool === "draw"));
  btnAnnotCopy.disabled = copyableAnnotations().length === 0;
  screenWrap.classList.toggle("annotating", annotMode);
  screenWrap.classList.toggle("tool-pick", annotMode && annotTool === "pick");

  if (annotMode) {
    dinput.textContent = "annotating";
    dinput.className = "pill warn";
  } else if (isWatchOnly) {
    dinput.textContent = "watch-only";
    dinput.className = "pill warn";
  } else if (!ws) {
    dinput.textContent = "idle";
    dinput.className = "pill";
  } else if (ws.readyState === WebSocket.OPEN) {
    dinput.textContent = "interactive";
    dinput.className = "pill ok";
  }
  applyPanelUi();
}

function setAspect(w, h) {
  if (w > 0 && h > 0) {
    screenWrap.style.setProperty("--ar", w + " / " + h);
  }
}

let lastGridSig = "";

function gridSignature(list) {
  if (!list.length) return "empty";
  return JSON.stringify(list.map((s) => [
    s.session_id, s.stream, s.connected, s.watchers > 0, s.watch_only, s.can_annotate,
    s.has_home, s.device_name, s.app_label, s.package, s.activity,
    s.display ? s.display.w : 0, s.display ? s.display.h : 0,
    s.project_dir, clientLabel(s),
  ]));
}

function renderEmptyGrid() {
  const empty = el("div", "empty");
  empty.appendChild(el("div", "outline"));
  const body = el("div");
  body.appendChild(el("h2", null, "No live sessions"));
  body.appendChild(el("p", null, "Start an app from a terminal, or let your agent call raydo_launch. It appears here by itself."));
  const row = el("div", "cmdline");
  row.appendChild(el("code", null, START_COMMAND));
  const copy = el("button", "btn small", "Copy");
  copy.type = "button";
  copy.addEventListener("click", () => copyTextToClipboard(START_COMMAND, copy, "Copy"));
  row.appendChild(copy);
  body.appendChild(row);
  empty.appendChild(body);
  grid.appendChild(empty);
}

function sessionCard(s) {
  const { w, h } = (s.display && s.display.w > 0 && s.display.h > 0) ? s.display : { w: 1080, h: 2400 };
  const card = el("button", "card" + (w > h ? " wide" : "") + (s.stream ? "" : " off"));
  card.type = "button";
  card.disabled = !s.stream;
  card._session = s;
  const tray = el("span", "tray");
  const fit = el("span", "fit");
  const shot = el("span", "shot", s.stream ? "Waiting for a picture" : "No live picture");
  shot.style.setProperty("--ar", w + " / " + h);
  card._shot = shot;
  fit.appendChild(shot);
  tray.appendChild(fit);
  card.appendChild(tray);
  const title = sessionTitle(s);
  const name = el("span", "pkg", title);
  name.title = title;
  card.appendChild(name);
  const foot = el("span", "foot");
  if (s.watch_only) {
    foot.appendChild(el("span", "pill warn", "verify, watch-only"));
  } else {
    foot.appendChild(el("span", "pill" + (s.stream ? " ok" : ""),
      s.stream ? (s.watchers > 0 ? "watching" : "live") : "no stream"));
  }
  foot.appendChild(el("span", "age", age(s.age_ms)));
  card.appendChild(foot);
  const pkg = el("span", "line mono", s.package || "package unknown");
  pkg.title = (s.package || "") + (s.activity ? "\n" + s.activity : "") + "\n" + w + "×" + h;
  card.appendChild(pkg);
  const where = [projectName(s.project_dir), clientLabel(s), s.session_id].filter((part) => part !== "-");
  const origin = el("span", "line", where.join(" · "));
  origin.title = s.project_dir || "";
  card.appendChild(origin);
  card.addEventListener("click", () => {
    if (card._session.stream) openSession(card._session);
  });
  showThumb(card);
  return card;
}

function renderGrid() {
  const sig = gridSignature(sessions);
  if (sig === lastGridSig && grid.children.length === (sessions.length || 1)) {
    for (let i = 0; i < sessions.length; i++) {
      const card = grid.children[i];
      if (!card) continue;
      card._session = sessions[i];
      const ageEl = card.querySelector(".age");
      if (ageEl) ageEl.textContent = age(sessions[i].age_ms);
    }
    return;
  }
  lastGridSig = sig;
  const focused = document.activeElement && document.activeElement._session;
  grid.textContent = "";
  grid.setAttribute("data-density", sessions.length > 8 ? "many" : (sessions.length > 3 ? "mid" : (sessions.length > 1 ? "few" : "one")));
  if (!sessions.length) {
    renderEmptyGrid();
    return;
  }
  for (const s of sessions) {
    const card = sessionCard(s);
    grid.appendChild(card);
    if (focused && focused.session_id === s.session_id) card.focus({ preventScroll: true });
  }
}

const thumbs = new Map();

function showThumb(card) {
  const s = card._session;
  const rec = thumbs.get(s.session_id);
  if (!rec || !rec.url || rec.gen !== s.guest_gen) return;
  const img = el("img");
  img.alt = "";
  img.src = rec.url;
  card._shot.textContent = "";
  card._shot.appendChild(img);
}

/// Refreshes card pictures while the list is on screen. The hub decides whether
/// a request costs a new capture.
async function refreshThumbs() {
  for (const [sid, rec] of thumbs) {
    if (sessions.some((s) => s.session_id === sid)) continue;
    if (rec.url) URL.revokeObjectURL(rec.url);
    thumbs.delete(sid);
  }
  if (current || document.hidden) return;
  for (const card of Array.from(grid.children)) {
    const s = card._session;
    if (!s || !s.stream) continue;
    const box = card.getBoundingClientRect();
    if (box.bottom < 0 || box.top > window.innerHeight) continue;
    let rec = thumbs.get(s.session_id);
    if (rec && rec.gen !== s.guest_gen) {
      if (rec.url) URL.revokeObjectURL(rec.url);
      rec = null;
    }
    if (!rec) {
      rec = { gen: s.guest_gen, url: "", at: 0 };
      thumbs.set(s.session_id, rec);
    }
    if (rec.at && Date.now() - rec.at < THUMB_REFRESH_MS) continue;
    rec.at = Date.now();
    try {
      const resp = await fetch(auth("/api/thumb/" + encodeURIComponent(s.session_id)), { cache: "no-store" });
      if (resp.status !== 200) continue;
      const blob = await resp.blob();
      if (thumbs.get(s.session_id) !== rec) continue;
      const old = rec.url;
      rec.url = URL.createObjectURL(blob);
      const live = Array.from(grid.children).find((c) => c._session && c._session.session_id === s.session_id);
      if (live) showThumb(live);
      if (old) URL.revokeObjectURL(old);
    } catch (_) {}
    if (current) return;
  }
}

async function refresh() {
  try {
    const response = await fetch(auth("/api/sessions"), { cache: "no-store" });
    if (!response.ok) throw new Error("HTTP " + response.status);
    const data = await response.json();
    hasPolledSessions = true;
    sessions = data.sessions || [];
    statusPill.textContent = sessions.length + (sessions.length === 1 ? " live session" : " live sessions");
    statusPill.className = sessions.length ? "pill ok" : "pill";
    if (!current) {
      renderGrid();
      refreshThumbs();
    }
    if (current) {
      const updated = sessions.find((s) => s.session_id === current.session_id);
      if (!updated) {
        markSessionEnded(current.session_id);
      } else if (
        sessionEnded ||
        (currentGuestGen !== null &&
          typeof updated.guest_gen === "number" &&
          updated.guest_gen !== currentGuestGen)
      ) {
        openSession(updated);
      } else {
        if (currentGuestGen === null && typeof updated.guest_gen === "number" && updated.guest_gen > 0) {
          currentGuestGen = updated.guest_gen;
        }
        if (updated.connected === true) {
          sessionEverConnected = true;
          disconnectedPolls = 0;
        } else if (updated.connected === false) {
          disconnectedPolls += 1;
          if (sessionEverConnected && !sessionEnded) {
            $("dstate").textContent = "reconnecting";
            $("dstate").className = "pill bad";
          }
        }
        if (!sessionEnded) {
          const prevHasHome = current.has_home;
          current = updated;
          if (typeof current.has_home !== "boolean" && typeof prevHasHome === "boolean") {
            current.has_home = prevHasHome;
          }
          $("dtitle").textContent = sessionTitle(updated);
          if (
            !pendingRotate &&
            updated.display && updated.display.w && updated.display.h &&
            (!frameSize.w || !frameSize.h ||
              ((updated.display.w < updated.display.h) === (frameSize.w < frameSize.h)))
          ) {
            const dispChanged =
              display.w > 0 && display.h > 0 &&
              (display.w !== updated.display.w || display.h !== updated.display.h);
            display = { w: updated.display.w, h: updated.display.h };
            setAspect(display.w, display.h);
            if (dispChanged) {
              screenEpoch += 1;
              invalidateMirrorTree(true);
            }
            positionMirrorDom();
          }
          if (updated.connected === false) activityFromStream = false;
          if (updated.activity) {
            applySnapshotActivity(updated.activity, true);
          }
          applyToolbarUi();
        }
      }
    }
  } catch (error) {
    statusPill.textContent = "hub unreachable · " + error.message;
    statusPill.className = "pill bad";
  }
  clearTimeout(pollTimer);
  pollTimer = setTimeout(refresh, 2000);
}

function resetPanelTouchState() {
  panelTouchState = { active: 0, maxPointers: 0, startX: 0, startY: 0, startTs: 0, gesture: null };
}

function clearPointerVisuals(entry, fadeTrail) {
  if (!entry) return;
  if (entry.dotEl) { entry.dotEl.remove(); entry.dotEl = null; }
  if (entry.mirrorDotEl) { entry.mirrorDotEl.remove(); entry.mirrorDotEl = null; }
  if (entry.pivotEl) { entry.pivotEl.remove(); entry.pivotEl = null; }
  if (entry.pinchLineEl) { entry.pinchLineEl.remove(); entry.pinchLineEl = null; }
  if (entry.trailEl) {
    const trail = entry.trailEl;
    entry.trailEl = null;
    if (fadeTrail) {
      requestAnimationFrame(() => trail.classList.add("trail-fade"));
      setTimeout(() => trail.remove(), 480);
    } else {
      trail.remove();
    }
  }
}

function clearAllPointerVisuals() {
  for (const entry of activePointers.values()) {
    clearPointerVisuals(entry, false);
  }
  gestureSvg.textContent = "";
}

function closeWs() {
  clearAllPointerVisuals();
  activePointers.clear();
  heldGuestKeys.clear();
  pendingRotate = null;
  wsQueue = [];
  if (ws) {
    try { ws.close(); } catch (_) {}
    ws = null;
  }
  failPendingCapabilities();
}

function isTerminalInput(msg) {
  if (!msg) return false;
  if (msg.t === "touch") return msg.phase === "up" || msg.phase === "cancel";
  if (msg.t === "key") return msg.phase === "up";
  return false;
}

function hasDecodedFrame() {
  return frameSize.w > 0 && frameSize.h > 0 && frame.width > 0 && frame.height > 0;
}

function isRotationPending() {
  if (pendingRotate !== null) return true;
  if (display.w && display.h && frameSize.w && frameSize.h) {
    return (display.w < display.h) !== (frameSize.w < frameSize.h);
  }
  return false;
}

function cancelActivePointers() {
  if (activePointers.size === 0) return;
  const entries = Array.from(activePointers.entries());
  for (const [pid, entry] of entries) {
    clearPointerVisuals(entry, false);
    try {
      if (screenWrap.hasPointerCapture && screenWrap.hasPointerCapture(pid)) {
        screenWrap.releasePointerCapture(pid);
      }
    } catch (_) {}
  }
  activePointers.clear();
  const [firstId, firstEntry] = entries[0];
  if (firstEntry) {
    sendInput({ t: "touch", phase: "cancel", id: firstId, x: firstEntry.x, y: firstEntry.y });
  }
}

function releaseHeldGuestKeys() {
  if (heldGuestKeys.size === 0) return;
  const keys = Array.from(heldGuestKeys);
  heldGuestKeys.clear();
  for (const kc of keys) {
    sendInput({ t: "key", code: kc, phase: "up" });
  }
}

function ensureWs() {
  if (!current || current.watch_only || sessionEnded) return null;
  if (!(typeof currentGuestGen === "number" && currentGuestGen > 0)) return null;
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return ws;
  }
  const proto = location.protocol === "https:" ? "wss://" : "ws://";
  const path = "/api/input/" + encodeURIComponent(current.session_id) + "?g=" + encodeURIComponent(currentGuestGen);
  const url = proto + location.host + auth(path);
  const sock = new WebSocket(url);
  ws = sock;
  dinput.textContent = "connecting…";
  dinput.className = "pill";
  sock.onopen = () => {
    if (ws !== sock) return;
    dinput.textContent = "interactive";
    dinput.className = "pill ok";
    while (wsQueue.length > 0 && sock.readyState === WebSocket.OPEN) {
      sock.send(wsQueue.shift().raw);
    }
  };
  sock.onmessage = (ev) => {
    if (ws !== sock) return;
    let msg = null;
    try { msg = JSON.parse(ev.data); } catch (_) { return; }
    if (!msg) return;
    if (msg.ok === false && msg.code === "SESSION_REPLACED") {
      if (current) markSessionEnded(current.session_id);
      return;
    }
    if (msg.ok === false && msg.code === "QUEUE_FULL" && msg.disconnected) {
      closeWs();
      return;
    }
    if (msg.ok === false && msg.code === "VERIFY_WATCH_ONLY") {
      if (current) current.watch_only = true;
      applyToolbarUi();
      closeWs();
      return;
    }
    if (msg.ok === false && msg.code === "HOME_UNAVAILABLE") {
      if (current) current.has_home = false;
      applyToolbarUi();
      return;
    }
    if (msg.ok === false && msg.t === "rotate") {
      pendingRotate = null;
      applyToolbarUi();
      return;
    }
    if (msg.t === "capability") {
      handleCapabilityReply(msg);
      return;
    }
    if (msg.ok && msg.t === "rotate") {
      cancelActivePointers();
      let dispChanged = false;
      if (msg.width > 0 && msg.height > 0) {
        dispChanged = display.w > 0 && display.h > 0 && (display.w !== msg.width || display.h !== msg.height);
        display = { w: msg.width, h: msg.height };
        setAspect(display.w, display.h);
      }
      if (typeof msg.rotation === "number") currentRotation = msg.rotation;
      if (dispChanged) {
        screenEpoch += 1;
        invalidateMirrorTree(true);
      }
      const targetSeq = Math.max(
        pendingRotate ? pendingRotate.minSeq : lastFrameGeneration + 1,
        typeof msg.frame_seq === "number" ? msg.frame_seq : 0
      );
      const orientOk = !(msg.width > 0 && msg.height > 0) || (
        frameSize.w > 0 && frameSize.h > 0 &&
        ((msg.width < msg.height) === (frameSize.w < frameSize.h))
      );
      if (lastFrameGeneration >= targetSeq && orientOk) {
        pendingRotate = null;
      } else {
        pendingRotate = {
          minSeq: targetSeq,
          expectedW: msg.width || 0,
          expectedH: msg.height || 0,
          awaitingReply: false,
        };
      }
      applyToolbarUi();
    }
  };
  sock.onclose = () => {
    if (ws !== sock) return;
    ws = null;
    wsQueue = [];
    pendingRotate = null;
    failPendingCapabilities();
    clearAllPointerVisuals();
    activePointers.clear();
    heldGuestKeys.clear();
    if (current) applyToolbarUi();
    if (current && !current.watch_only) {
      dinput.textContent = "idle";
      dinput.className = "pill";
    }
  };
  sock.onerror = () => {
    if (ws === sock && current && !current.watch_only) {
      dinput.textContent = "input error";
      dinput.className = "pill bad";
    }
  };
  return sock;
}

function sendInput(msg) {
  if (!current) return false;
  if (current.watch_only) {
    applyToolbarUi();
    return false;
  }
  const sock = ensureWs();
  if (!sock) return false;
  const raw = JSON.stringify(msg);
  if (sock.readyState === WebSocket.OPEN) {
    sock.send(raw);
  } else if (sock.readyState === WebSocket.CONNECTING) {
    // Coalesce only when the queue tail itself is a touch move for the same
    // pointer; never scan past intervening commands such as rotate.
    if (msg.t === "touch" && msg.phase === "move" && wsQueue.length > 0) {
      const tail = wsQueue[wsQueue.length - 1].msg;
      if (tail && tail.t === "touch" && tail.phase === "move" && tail.id === msg.id) {
        wsQueue[wsQueue.length - 1] = { msg, raw };
        return true;
      }
    }
    if (wsQueue.length >= 128) {
      if (isTerminalInput(msg)) {
        // Only evict a queued touch move; never evict a queued down/press.
        const evictIdx = wsQueue.findIndex(
          (item) => item.msg && item.msg.t === "touch" && item.msg.phase === "move"
        );
        if (evictIdx >= 0) {
          wsQueue.splice(evictIdx, 1);
        } else {
          closeWs();
          return false;
        }
      } else {
        return false;
      }
    }
    wsQueue.push({ msg, raw });
  }
  return true;
}

function renderedImageRect() {
  const rect = frame.getBoundingClientRect();
  const nw = frameSize.w || frame.width || display.w || 1080;
  const nh = frameSize.h || frame.height || display.h || 2400;
  if (!rect.width || !rect.height || !nw || !nh) return rect;
  const imgRatio = nw / nh;
  const boxRatio = rect.width / rect.height;
  let w = rect.width, h = rect.height, left = rect.left, top = rect.top;
  if (boxRatio > imgRatio) {
    w = rect.height * imgRatio;
    left = rect.left + (rect.width - w) / 2;
  } else {
    h = rect.width / imgRatio;
    top = rect.top + (rect.height - h) / 2;
  }
  return { left, top, width: w, height: h, right: left + w, bottom: top + h };
}

function clientToDisplay(clientX, clientY, clampOutside) {
  if (!hasDecodedFrame() || isRotationPending()) return null;
  const r = renderedImageRect();
  const dw = display.w || frameSize.w || frame.width || 1080;
  const dh = display.h || frameSize.h || frame.height || 2400;
  if (!r.width || !r.height) return null;
  let nx = (clientX - r.left) / r.width;
  let ny = (clientY - r.top) / r.height;
  if (!clampOutside && (nx < 0 || nx > 1 || ny < 0 || ny > 1)) return null;
  nx = Math.max(0, Math.min(1, nx));
  ny = Math.max(0, Math.min(1, ny));
  return {
    x: Math.max(0, Math.min(dw - 1, Math.round(nx * (dw - 1)))),
    y: Math.max(0, Math.min(dh - 1, Math.round(ny * (dh - 1)))),
  };
}

const CRLF2 = new Uint8Array([13, 10, 13, 10]);

function indexOfBytes(hay, needle, from) {
  const start = from || 0;
  const limit = hay.length - needle.length;
  outer: for (let i = start; i <= limit; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (hay[i + j] !== needle[j]) continue outer;
    }
    return i;
  }
  return -1;
}

function concatBytes(a, b) {
  if (!a.length) return b;
  if (!b.length) return a;
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

function stopFrameStream() {
  frameGeneration += 1;
  if (streamAbort) {
    try { streamAbort.abort(); } catch (_) {}
    streamAbort = null;
  }
}

function clearFrameCanvas() {
  frameSize = { w: 0, h: 0 };
  lastFrameSeq = 0;
  lastFrameGeneration = 0;
  if (frameCtx && frame.width && frame.height) {
    frameCtx.clearRect(0, 0, frame.width, frame.height);
  }
  frame.width = 0;
  frame.height = 0;
  btnShot.disabled = true;
}

async function drawDecodedFrame(part, sid, gen, ctrl) {
  const blob = new Blob([part.payload], { type: part.contentType || "image/png" });
  const bmp = await createImageBitmap(blob);
  if (
    ctrl.signal.aborted ||
    streamAbort !== ctrl ||
    frameGeneration !== gen ||
    sessionEnded ||
    !current ||
    current.session_id !== sid ||
    (currentGuestGen !== null && part.guestGen && part.guestGen !== currentGuestGen)
  ) {
    bmp.close();
    return;
  }
  const prevW = frameSize.w;
  const prevH = frameSize.h;
  const sameShape = display.w > 0 && display.h > 0 &&
    Math.abs(prevW * bmp.height - prevH * bmp.width) <= 2 * Math.max(prevW, prevH, bmp.width, bmp.height);
  const coordSpaceChanged =
    prevW > 0 && prevH > 0 && !sameShape && (prevW !== bmp.width || prevH !== bmp.height);
  const prevOrientationFlipped =
    prevW > 0 && prevH > 0 && ((prevW < prevH) !== (bmp.width < bmp.height));
  if (prevOrientationFlipped) {
    cancelActivePointers();
  }
  if (frame.width !== bmp.width || frame.height !== bmp.height) {
    frame.width = bmp.width;
    frame.height = bmp.height;
  }
  frameSize = { w: bmp.width, h: bmp.height };
  if (typeof part.frameSeq === "number" && part.frameSeq > lastFrameSeq) {
    lastFrameSeq = part.frameSeq;
  }
  lastFrameGeneration = Math.max(lastFrameGeneration, part.frameGeneration || 0);
  if (frameCtx) {
    frameCtx.drawImage(bmp, 0, 0);
  }
  bmp.close();
  btnShot.disabled = !hasDecodedFrame();
  markLive();
  setAspect(frameSize.w, frameSize.h);
  const wasRotatePending = isRotationPending();
  if (pendingRotate && !pendingRotate.awaitingReply) {
    const orientOk =
      !(pendingRotate.expectedW > 0 && pendingRotate.expectedH > 0) ||
      ((pendingRotate.expectedW < pendingRotate.expectedH) === (frameSize.w < frameSize.h));
    if (lastFrameGeneration >= pendingRotate.minSeq && orientOk) {
      pendingRotate = null;
    }
  }
  if (!pendingRotate && display.w && display.h && ((display.w < display.h) !== (frameSize.w < frameSize.h))) {
    display = { w: display.h, h: display.w };
  }
  if (wasRotatePending !== isRotationPending()) {
    applyToolbarUi();
  }
  if (coordSpaceChanged) {
    screenEpoch += 1;
    invalidateMirrorTree(true);
  }
  positionMirrorDom();
  if (!coordSpaceChanged && lastFrameSeq !== lastTreeFrameSeq) {
    scheduleTreeRefresh(300, false);
  }
}

async function startFrameStream(sid) {
  stopFrameStream();
  const gen = ++frameGeneration;
  const ctrl = new AbortController();
  streamAbort = ctrl;
  const decoder = new TextDecoder();
  let retryDelay = 400;

  while (!ctrl.signal.aborted && streamAbort === ctrl && current && current.session_id === sid && !sessionEnded) {
    let reader = null;
    try {
      const expectedGen = (typeof currentGuestGen === "number" && currentGuestGen > 0)
        ? currentGuestGen
        : null;
      const framePath = "/api/frames/" + encodeURIComponent(sid)
        + (expectedGen !== null ? "?g=" + encodeURIComponent(expectedGen) : "");
      const response = await fetch(auth(framePath), {
        cache: "no-store",
        signal: ctrl.signal,
      });
      if (response.status === 404 || response.status === 409) {
        markSessionEnded(sid);
        return;
      }
      if (!response.ok || !response.body) {
        throw new Error("HTTP " + response.status);
      }
      const headerGen = Number.parseInt(response.headers.get("X-Guest-Gen") || "", 10) || 0;
      if (headerGen > 0) {
        if (currentGuestGen !== null && headerGen !== currentGuestGen) {
          markSessionEnded(sid);
          return;
        }
        currentGuestGen = headerGen;
      }
      const streamGuestGen = headerGen || expectedGen || 0;
      reader = response.body.getReader();
      let buf = new Uint8Array(0);
      while (!ctrl.signal.aborted && streamAbort === ctrl && !sessionEnded) {
        const { value, done } = await reader.read();
        if (done) break;
        if (!value || !value.length) continue;
        buf = concatBytes(buf, value);
        let latest = null;
        while (true) {
          const hdrEnd = indexOfBytes(buf, CRLF2, 0);
          if (hdrEnd < 0) break;
          const hdrText = decoder.decode(buf.subarray(0, hdrEnd));
          let contentType = "image/png";
          let contentLength = -1;
          let frameSeq = 0;
          let frameGeneration = 0;
          for (const line of hdrText.split(/\r?\n/)) {
            const colon = line.indexOf(":");
            if (colon <= 0) continue;
            const k = line.slice(0, colon).trim().toLowerCase();
            const v = line.slice(colon + 1).trim();
            if (k === "content-type") contentType = v;
            else if (k === "content-length") contentLength = Number.parseInt(v, 10);
            else if (k === "x-frame-seq") frameSeq = Number.parseInt(v, 10) || 0;
            else if (k === "x-frame-generation") frameGeneration = Number.parseInt(v, 10) || 0;
          }
          const bodyStart = hdrEnd + 4;
          if (!(contentLength > 0)) {
            buf = buf.slice(bodyStart);
            continue;
          }
          if (buf.length < bodyStart + contentLength) break;
          const payload = buf.slice(bodyStart, bodyStart + contentLength);
          let nextStart = bodyStart + contentLength;
          if (nextStart + 2 <= buf.length && buf[nextStart] === 13 && buf[nextStart + 1] === 10) {
            nextStart += 2;
          }
          buf = buf.slice(nextStart);
          latest = { contentType, payload, frameSeq, frameGeneration, guestGen: streamGuestGen };
        }
        if (latest) {
          retryDelay = 400;
          await drawDecodedFrame(latest, sid, gen, ctrl);
        }
      }
    } catch (error) {
      if (ctrl.signal.aborted || streamAbort !== ctrl || sessionEnded) return;
    } finally {
      if (reader) {
        try { await reader.cancel(); } catch (_) {}
      }
    }
    if (ctrl.signal.aborted || streamAbort !== ctrl || !current || current.session_id !== sid || sessionEnded) {
      return;
    }
    const liveEntry = sessions.find((s) => s.session_id === sid);
    if (
      hasPolledSessions &&
      (!liveEntry ||
        (currentGuestGen !== null &&
          typeof liveEntry.guest_gen === "number" &&
          liveEntry.guest_gen !== currentGuestGen))
    ) {
      markSessionEnded(sid);
      return;
    }
    $("offline").textContent = "stream offline · reconnecting…";
    $("offline").hidden = false;
    $("dstate").textContent = "reconnecting";
    $("dstate").className = "pill bad";
    const delay = retryDelay;
    retryDelay = Math.min(retryDelay * 2, 5000);
    await new Promise((resolve) => {
      const t = setTimeout(resolve, delay);
      ctrl.signal.addEventListener("abort", () => {
        clearTimeout(t);
        resolve();
      }, { once: true });
    });
  }
}

function hideOpenUrlPop() {
  if (openUrlPop) openUrlPop.hidden = true;
  if (btnOpenUrl) btnOpenUrl.setAttribute("aria-expanded", "false");
  if (openUrlStatus) {
    openUrlStatus.hidden = true;
    openUrlStatus.textContent = "";
    openUrlStatus.className = "url-status";
  }
}

function toggleHelp(open) {
  helpPop.hidden = !open;
  btnHelp.setAttribute("aria-expanded", String(open));
}

// A late reply must not write into whichever detail view is open by then.
function beginDetailView() {
  detailView += 1;
  if (openUrlGo) openUrlGo.disabled = false;
}

function openSession(s) {
  beginDetailView();
  closeWs();
  stopFrameStream();
  if (source) { source.close(); source = null; }
  clearFrameCanvas();
  resetPanelTouchState();
  pinchMode = false;
  hideOpenUrlPop();
  toggleHelp(false);
  overlay.textContent = "";
  gestureSvg.textContent = "";
  clearCapabilityPrompts();
  resetMirrorDom();
  resetAnnotationsState();
  sessionEnded = false;
  sessionEverConnected = false;
  disconnectedPolls = 0;
  current = s;
  liveActivity = (s && typeof s.activity === "string") ? s.activity : "";
  activityFromStream = false;
  screenEpoch += 1;
  currentGuestGen = (typeof s.guest_gen === "number" && s.guest_gen > 0) ? s.guest_gen : null;
  pendingRotate = null;
  display = { w: (s.display && s.display.w) || 0, h: (s.display && s.display.h) || 0 };
  currentRotation = (display.w > display.h) ? 1 : 0;
  grid.hidden = true;
  detail.hidden = false;
  document.body.classList.add("watching");
  $("dtitle").textContent = sessionTitle(s);
  $("dsub").textContent = [s.session_id, clientLabel(s), projectName(s.project_dir)].filter((part) => part !== "-").join(" · ");
  $("dsub").title = [s.package, s.project_dir].filter(Boolean).join("\n");
  $("dactivity").textContent = liveActivity || "-";
  eventsList.textContent = "";
  $("dstate").textContent = s.stream ? "connecting" : "no stream";
  $("dstate").className = "pill";
  $("offline").textContent = "stream offline · reconnecting…";
  $("offline").hidden = true;
  setAsideTab("activity");
  applyToolbarUi();
  if (s.stream) {
    setAspect(display.w, display.h);
    connectEvents(s);
    const sid = s.session_id;
    afterLoad(() => {
      if (current && current.session_id === sid && !sessionEnded) {
        startFrameStream(sid);
      }
    });
  }
  if (canReadTree(s)) {
    scheduleTreeRefresh(150, true);
  }
  if (canAnnotateSession(s)) {
    fetchAnnotations();
  }
  location.hash = "s=" + encodeURIComponent(s.session_id);
  history.replaceState(null, "", location.pathname + location.search + location.hash);
  screenWrap.focus({ preventScroll: true });
}

function closeSession() {
  beginDetailView();
  sessionEnded = false;
  sessionEverConnected = false;
  disconnectedPolls = 0;
  pinchMode = false;
  hideOpenUrlPop();
  resetPanelTouchState();
  closeWs();
  stopFrameStream();
  if (source) { source.close(); source = null; }
  clearFrameCanvas();
  overlay.textContent = "";
  gestureSvg.textContent = "";
  clearCapabilityPrompts();
  resetMirrorDom();
  resetAnnotationsState();
  current = null;
  liveActivity = "";
  activityFromStream = false;
  screenEpoch += 1;
  currentGuestGen = null;
  pendingRotate = null;
  detail.hidden = true;
  grid.hidden = false;
  document.body.classList.remove("watching");
  $("offline").textContent = "stream offline · reconnecting…";
  $("offline").hidden = true;
  location.hash = "";
  history.replaceState(null, "", location.pathname + location.search);
  refresh();
}

function markLive() {
  if (sessionEnded) return;
  sessionEverConnected = true;
  disconnectedPolls = 0;
  $("offline").textContent = "stream offline · reconnecting…";
  $("offline").hidden = true;
  $("dstate").textContent = "live";
  $("dstate").className = "pill ok";
}

function markSessionEnded(sid) {
  if (!current || (sid && current.session_id !== sid)) return;
  sessionEnded = true;
  pinchMode = false;
  annotMode = false;
  annotDraft = null;
  hoveredMirrorNode = null;
  showAnnotScreenNotice("");
  closeAnnotPopover();
  cancelMirrorFetch();
  resetPanelTouchState();
  closeWs();
  stopFrameStream();
  if (source) { source.close(); source = null; }
  applyToolbarUi();
  renderAnnotOverlay();
  $("offline").textContent = "session ended";
  $("offline").hidden = false;
  $("dstate").textContent = "session ended";
  $("dstate").className = "pill bad";
}

function connectEvents(s) {
  source = new EventSource(auth("/api/events/" + encodeURIComponent(s.session_id)));
  source.addEventListener("replaced", () => {
    if (current) markSessionEnded(current.session_id);
  });
  source.addEventListener("state", (message) => {
    if (sessionEnded) return;
    let data = {};
    try { data = JSON.parse(message.data); } catch (error) { return; }
    if (typeof data.guest_gen === "number" && data.guest_gen > 0) {
      if (currentGuestGen !== null && data.guest_gen !== currentGuestGen) {
        if (current) markSessionEnded(current.session_id);
        return;
      }
      currentGuestGen = data.guest_gen;
    }
    const entry = data.entry || {};
    const hello = data.hello || {};
    if (
      !pendingRotate &&
      entry.display && entry.display.w && entry.display.h &&
      (!frameSize.w || !frameSize.h ||
        ((entry.display.w < entry.display.h) === (frameSize.w < frameSize.h)))
    ) {
      const dispChanged =
        display.w > 0 && display.h > 0 &&
        (display.w !== entry.display.w || display.h !== entry.display.h);
      display = { w: entry.display.w, h: entry.display.h };
      setAspect(display.w, display.h);
      if (dispChanged) {
        screenEpoch += 1;
        invalidateMirrorTree(true);
      }
      positionMirrorDom();
    }
    if (data.connected === false) activityFromStream = false;
    if (current) {
      const prevCanTree = canReadTree(current);
      if (typeof entry.watch_only === "boolean") {
        current.watch_only = entry.watch_only;
      }
      if (typeof entry.can_annotate === "boolean") {
        current.can_annotate = entry.can_annotate;
      }
      if (typeof entry.has_tree === "boolean") {
        current.has_tree = entry.has_tree;
      }
      if (!prevCanTree && canReadTree(current)) {
        scheduleTreeRefresh(150, true);
      }
      if (typeof entry.has_home === "boolean") {
        current.has_home = entry.has_home;
      } else if (typeof hello.has_home === "boolean") {
        current.has_home = hello.has_home;
      }
      if (entry.activity) {
        applySnapshotActivity(entry.activity, true);
      }
      applyToolbarUi();
    } else if (entry.activity) {
      applySnapshotActivity(entry.activity, false);
    }
    if (data.connected === true) {
      sessionEverConnected = true;
      disconnectedPolls = 0;
    }
    $("offline").textContent = "stream offline · reconnecting…";
    $("offline").hidden = !!data.connected;
    $("dstate").textContent = data.connected ? "live" : "reconnecting";
    $("dstate").className = "pill" + (data.connected ? " ok" : " bad");
  });
  source.addEventListener("ev", (message) => {
    if (sessionEnded) return;
    let data = {};
    try { data = JSON.parse(message.data); } catch (error) { return; }
    markLive();
    onEvent(data.event || {}, data.kind || "event");
  });
  source.addEventListener("lag", (message) => {
    if (sessionEnded) return;
    resetPanelTouchState();
    activityFromStream = false;
    let data = {};
    try { data = JSON.parse(message.data); } catch (error) { return; }
    if (data.missed) addEvent({ cmd: "…", status: "", text: data.missed + " earlier events dropped" }, "lag");
  });
  source.onopen = () => {
    if (sessionEnded) return;
    $("offline").textContent = "stream offline · reconnecting…";
    $("offline").hidden = true;
  };
  source.onerror = () => {
    if (sessionEnded) return;
    activityFromStream = false;
    $("offline").textContent = "stream offline · reconnecting…";
    $("offline").hidden = false;
    $("dstate").textContent = "reconnecting";
    $("dstate").className = "pill bad";
  };
}

function displayToOverlayPx(pt) {
  const dw = display.w || frameSize.w || frame.width || 1080;
  const dh = display.h || frameSize.h || frame.height || 2400;
  const imgRect = renderedImageRect();
  const ovRect = overlay.getBoundingClientRect();
  if (!imgRect.width || !imgRect.height || !ovRect.width || !ovRect.height) return null;
  return {
    x: (imgRect.left - ovRect.left) + (pt.x / dw) * imgRect.width,
    y: (imgRect.top - ovRect.top) + (pt.y / dh) * imgRect.height,
  };
}

function mirrorDisplayPoint(pt) {
  const dw = display.w || frameSize.w || frame.width || 1080;
  const dh = display.h || frameSize.h || frame.height || 2400;
  const cx = (dw - 1) / 2;
  const cy = (dh - 1) / 2;
  return {
    x: Math.max(0, Math.min(dw - 1, Math.round(2 * cx - pt.x))),
    y: Math.max(0, Math.min(dh - 1, Math.round(2 * cy - pt.y))),
  };
}

function syntheticMirrorId(pid) {
  return 1000000 + (Math.abs(Number(pid) || 0) % 100000);
}

function svgEl(tag, attrs) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    node.setAttribute(k, String(v));
  }
  return node;
}

function updatePointerVisuals(entry) {
  const p = displayToOverlayPx(entry);
  if (!p) return;
  if (entry.dotEl) {
    entry.dotEl.style.left = p.x + "px";
    entry.dotEl.style.top = p.y + "px";
  }
  if (entry.trailEl) {
    entry.overlayPts.push(p.x.toFixed(1) + "," + p.y.toFixed(1));
    if (entry.overlayPts.length > 256) entry.overlayPts.shift();
    entry.trailEl.setAttribute("points", entry.overlayPts.join(" "));
  }
  if (entry.mirrorPt) {
    const mp = displayToOverlayPx(entry.mirrorPt);
    if (mp) {
      if (entry.mirrorDotEl) {
        entry.mirrorDotEl.style.left = mp.x + "px";
        entry.mirrorDotEl.style.top = mp.y + "px";
      }
      if (entry.pinchLineEl) {
        entry.pinchLineEl.setAttribute("x1", p.x.toFixed(1));
        entry.pinchLineEl.setAttribute("y1", p.y.toFixed(1));
        entry.pinchLineEl.setAttribute("x2", mp.x.toFixed(1));
        entry.pinchLineEl.setAttribute("y2", mp.y.toFixed(1));
      }
      if (entry.pivotEl) {
        entry.pivotEl.style.left = ((p.x + mp.x) / 2) + "px";
        entry.pivotEl.style.top = ((p.y + mp.y) / 2) + "px";
      }
    }
  }
}

function clearCapabilityPrompts() {
  capabilityCards.clear();
  pendingCapabilities.clear();
  if (capTray) capTray.textContent = "";
}

function copyTextToClipboard(text, button, fallbackLabel, copiedLabel) {
  const show = (label) => {
    if (!button) return;
    const prev = button.textContent;
    button.textContent = label;
    setTimeout(() => { button.textContent = fallbackLabel || prev; }, 1400);
  };
  const done = () => show(copiedLabel || "Copied");
  const fallback = () => {
    let ta = null;
    let copied = false;
    try {
      ta = document.createElement("textarea");
      ta.value = text;
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      copied = document.execCommand("copy") === true;
    } catch (_) {}
    if (ta) ta.remove();
    if (copied) done();
    else show("Copy failed");
  };
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(done).catch(fallback);
  } else {
    fallback();
  }
}

function dismissCapabilityPrompt(seq) {
  const rec = capabilityCards.get(seq);
  if (!rec) return;
  capabilityCards.delete(seq);
  rec.card.remove();
}

function showCapabilityPrompt(prompt) {
  if (!capTray || !prompt || typeof prompt.seq !== "number") return;
  if (capabilityCards.has(prompt.seq)) return;
  while (capabilityCards.size >= 3) {
    const oldest = capabilityCards.keys().next().value;
    if (oldest === undefined) break;
    dismissCapabilityPrompt(oldest);
  }
  const opts = Array.isArray(prompt.options) ? prompt.options : [];
  const isPicker = opts.some((o) => o && (o.kind === "file_picker" || o.kind === "cancel_picker"));
  const isInfo = prompt.trigger === "intent_captured" || prompt.trigger === "gms_probed";
  const card = el("div", "cap-card" + (isInfo ? " info" : ""));
  const head = el("div", "cap-head");
  const badgeLabel = prompt.trigger === "gms_probed" ? "gms absent" : isPicker ? "file picker" : (isInfo ? "external intent" : "capability off");
  head.appendChild(el("span", "cap-badge", badgeLabel));
  head.appendChild(el("div", "cap-title", prompt.title || "Capability needed"));
  const closeBtn = el("button", "cap-x", "×");
  closeBtn.type = "button";
  closeBtn.title = "Dismiss";
  closeBtn.setAttribute("aria-label", "Dismiss");
  closeBtn.addEventListener("click", () => dismissCapabilityPrompt(prompt.seq));
  head.appendChild(closeBtn);
  card.appendChild(head);

  if (prompt.message) {
    card.appendChild(el("div", "cap-msg", prompt.message));
  }
  if (prompt.request) {
    card.appendChild(el("div", "cap-req", prompt.request));
  }

  const actions = el("div", "cap-actions");
  const statusEl = el("div", "cap-status");
  statusEl.hidden = true;
  const buttons = [];
  let primaryUsed = false;

  const pickerUrl = (params) => {
    const sid = current ? encodeURIComponent(current.session_id) : "";
    const qs = new URLSearchParams();
    if (typeof currentGuestGen === "number" && currentGuestGen > 0) {
      qs.set("g", String(currentGuestGen));
    }
    for (const [k, v] of Object.entries(params || {})) {
      if (v !== undefined && v !== null && v !== "") qs.set(k, String(v));
    }
    const q = qs.toString();
    return auth("/api/picker/" + sid + (q ? "?" + q : ""));
  };

  for (const opt of opts) {
    if (!opt || typeof opt !== "object") continue;
    if (opt.kind === "hot_attach") {
      const btn = el("button", "btn small" + (!primaryUsed ? " primary" : ""), opt.label || "Enable");
      primaryUsed = true;
      btn.type = "button";
      if (current && current.watch_only) {
        btn.disabled = true;
        btn.title = "watch-only: verify run";
      }
      btn.addEventListener("click", () => {
        if (current && current.watch_only) return;
        for (const b of buttons) b.disabled = true;
        statusEl.hidden = false;
        statusEl.className = "cap-status";
        statusEl.textContent = "Enabling…";
        pendingCapabilities.add(prompt.seq);
        const ok = sendInput({
          t: "capability",
          prompt_seq: prompt.seq,
          option_id: opt.id || null,
          modules: Array.isArray(opt.modules) ? opt.modules : [],
          control: opt.control || null,
          replay_intent: typeof opt.replay_intent === "number" ? opt.replay_intent : null,
        });
        if (!ok) {
          pendingCapabilities.delete(prompt.seq);
          for (const b of buttons) b.disabled = !!(current && current.watch_only);
          statusEl.className = "cap-status bad";
          statusEl.textContent = "Could not send request (session not interactive).";
        }
      });
      buttons.push(btn);
      actions.appendChild(btn);
    } else if (opt.kind === "file_picker") {
      const btn = el("button", "btn small" + (!primaryUsed ? " primary" : ""), opt.label || "Choose file…");
      primaryUsed = true;
      btn.type = "button";
      const fileInput = document.createElement("input");
      fileInput.type = "file";
      fileInput.hidden = true;
      if (opt.accept) fileInput.accept = opt.accept;
      if (current && (current.watch_only || sessionEnded)) {
        btn.disabled = true;
        btn.title = current.watch_only ? "watch-only: verify run" : "session ended";
      }
      btn.addEventListener("click", () => {
        if (!current || current.watch_only || sessionEnded) return;
        fileInput.value = "";
        fileInput.click();
      });
      fileInput.addEventListener("change", async () => {
        const file = fileInput.files && fileInput.files[0];
        if (!file || !current || current.watch_only || sessionEnded) return;
        if (file.size > MAX_PICKER_BYTES) {
          statusEl.hidden = false;
          statusEl.className = "cap-status bad";
          statusEl.textContent = "File exceeds the 25 MiB picker upload limit.";
          return;
        }
        const rec = capabilityCards.get(prompt.seq);
        const view = detailView;
        for (const b of buttons) b.disabled = true;
        statusEl.hidden = false;
        statusEl.className = "cap-status";
        statusEl.textContent = "Uploading " + (file.name || "file") + "…";
        try {
          const url = pickerUrl({
            name: file.name || "picked-file.bin",
            seq: typeof opt.capture_seq === "number" ? opt.capture_seq : "",
            mime: file.type || "",
          });
          const resp = await fetch(url, {
            method: "POST",
            // The file's own type travels as `mime`.
            headers: { "Content-Type": "application/octet-stream" },
            body: file,
          });
          let data = {};
          try { data = await resp.json(); } catch (_) {}
          if (!resp.ok || data.ok === false) {
            throw new Error(data.error || data.code || ("HTTP " + resp.status));
          }
          if (view === detailView) {
            addEvent({
              source: "panel",
              cmd: "pick_file",
              status: "ok",
              text: file.name || "file",
              ts_ms: Date.now(),
            }, "action");
          }
          statusEl.className = "cap-status ok";
          statusEl.textContent = "Delivered " + (file.name || "file") + ".";
          setTimeout(() => {
            if (capabilityCards.get(prompt.seq) === rec) dismissCapabilityPrompt(prompt.seq);
          }, 750);
        } catch (err) {
          for (const b of buttons) b.disabled = !!(current && (current.watch_only || sessionEnded));
          statusEl.className = "cap-status bad";
          statusEl.textContent = (err && err.message) ? err.message : "Failed to deliver file.";
        }
      });
      buttons.push(btn);
      actions.appendChild(btn);
      card.appendChild(fileInput);
    } else if (opt.kind === "cancel_picker") {
      const btn = el("button", "btn small", opt.label || "Cancel picker");
      btn.type = "button";
      if (current && (current.watch_only || sessionEnded)) {
        btn.disabled = true;
        btn.title = current.watch_only ? "watch-only: verify run" : "session ended";
      }
      btn.addEventListener("click", async () => {
        if (!current || current.watch_only || sessionEnded) return;
        const rec = capabilityCards.get(prompt.seq);
        const view = detailView;
        for (const b of buttons) b.disabled = true;
        statusEl.hidden = false;
        statusEl.className = "cap-status";
        statusEl.textContent = "Cancelling picker…";
        try {
          const payload = { cancel: true };
          if (typeof opt.capture_seq === "number") payload.capture_seq = opt.capture_seq;
          const resp = await fetch(pickerUrl({}), {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(payload),
          });
          let data = {};
          try { data = await resp.json(); } catch (_) {}
          if (!resp.ok || data.ok === false) {
            throw new Error(data.error || data.code || ("HTTP " + resp.status));
          }
          if (view === detailView) {
            addEvent({
              source: "panel",
              cmd: "pick_file",
              status: "ok",
              note: "cancelled",
              ts_ms: Date.now(),
            }, "action");
          }
          statusEl.className = "cap-status ok";
          statusEl.textContent = "Picker cancelled.";
          setTimeout(() => {
            if (capabilityCards.get(prompt.seq) === rec) dismissCapabilityPrompt(prompt.seq);
          }, 750);
        } catch (err) {
          for (const b of buttons) b.disabled = !!(current && (current.watch_only || sessionEnded));
          statusEl.className = "cap-status bad";
          statusEl.textContent = (err && err.message) ? err.message : "Failed to cancel picker.";
        }
      });
      buttons.push(btn);
      actions.appendChild(btn);
    } else if (opt.kind === "relaunch_required") {
      const specs = Array.isArray(opt.modules)
        ? opt.modules.map((m) => (m.id || "") + ":" + (m.profile || "real")).filter(Boolean).join(",")
        : "";
      const flag = specs ? "--services " + specs : "";
      const btn = el("button", "btn small", opt.label || "Copy launch flag");
      btn.type = "button";
      btn.title = flag || "Requires relaunching with this module enabled";
      btn.addEventListener("click", () => {
        if (flag) copyTextToClipboard(flag, btn, opt.label || "Copy launch flag");
      });
      actions.appendChild(btn);
    } else if (opt.kind === "info_only" && opt.url) {
      const btn = el("button", "btn small primary", opt.label || "Copy URL");
      btn.type = "button";
      btn.title = opt.url;
      btn.addEventListener("click", () => {
        copyTextToClipboard(opt.url, btn, opt.label || "Copy URL");
      });
      actions.appendChild(btn);
    }
  }

  const dismissBtn = el("button", "btn small", "Dismiss");
  dismissBtn.type = "button";
  dismissBtn.addEventListener("click", () => dismissCapabilityPrompt(prompt.seq));
  actions.appendChild(dismissBtn);

  card.appendChild(actions);
  card.appendChild(statusEl);
  capTray.appendChild(card);
  capabilityCards.set(prompt.seq, { card, buttons, statusEl, prompt });
}

// Socket closed with capability actions unanswered: the action may or may not
// have been dispatched. Re-enable the card for an explicit retry; never replay.
function failPendingCapabilities() {
  for (const seq of pendingCapabilities) {
    const rec = capabilityCards.get(seq);
    if (!rec) continue;
    for (const b of rec.buttons) b.disabled = !!(current && current.watch_only);
    rec.statusEl.hidden = false;
    rec.statusEl.className = "cap-status bad";
    rec.statusEl.textContent =
      "Connection lost: the result is uncertain (the action may have been applied). Check the session, then retry if needed.";
  }
  pendingCapabilities.clear();
}

function handleCapabilityReply(msg) {
  const seq = typeof msg.prompt_seq === "number" ? msg.prompt_seq : null;
  if (seq !== null) pendingCapabilities.delete(seq);
  const rec = seq !== null ? capabilityCards.get(seq) : null;
  if (msg.ok) {
    addEvent({
      source: "panel",
      cmd: "capability",
      status: "ok",
      text: rec && rec.prompt ? rec.prompt.title : (msg.option_id || "enabled"),
      ts_ms: Date.now(),
    }, "capability");
    if (rec) {
      rec.statusEl.hidden = false;
      rec.statusEl.className = "cap-status ok";
      rec.statusEl.textContent = "Enabled.";
      setTimeout(() => {
        if (capabilityCards.get(seq) === rec) dismissCapabilityPrompt(seq);
      }, 750);
    }
  } else {
    addEvent({
      source: "panel",
      cmd: "capability",
      status: msg.code || "error",
      note: msg.error || "capability action failed",
      ts_ms: Date.now(),
    }, "capability");
    if (rec) {
      for (const b of rec.buttons) b.disabled = !!(current && current.watch_only);
      rec.statusEl.hidden = false;
      rec.statusEl.className = "cap-status bad";
      rec.statusEl.textContent = msg.error || msg.code || "Failed to enable capability.";
    }
  }
}

/// A UI tree read changes nothing on screen. This page causes most of them and
/// the feed labels every one `agent`, so they are not listed, and they must not
/// ask for another read: that would repeat for as long as the page is open.
function isTreeRead(event) {
  return event.kind === "action" && event.cmd === "tree" && (!event.status || event.status === "ok");
}

function onEvent(event, kind) {
  if (event.kind === "capability_prompt" && event.prompt) {
    showCapabilityPrompt(event.prompt);
    addEvent({
      source: "raydo",
      cmd: "capability",
      status: event.prompt.trigger || "prompt",
      text: event.prompt.title || "",
      note: event.prompt.request || "",
      ts_ms: event.prompt.utc_ms || Date.now(),
    }, "capability_prompt");
    return;
  }
  if (kind === "activity") {
    if (event.activity) {
      applyStreamActivity(event.activity);
    } else {
      $("dactivity").textContent = "-";
    }
    addEvent(event, kind);
    return;
  }
  if (event.kind === "activity" && event.activity) {
    applyStreamActivity(event.activity);
    addEvent(event, "activity");
    return;
  }
  if (event.kind === "action" && event.cmd === "rotate" && event.status === "ok") {
    cancelActivePointers();
    if (
      typeof event.frame_seq === "number" &&
      event.frame_seq > lastFrameGeneration &&
      (!pendingRotate || (!pendingRotate.awaitingReply && event.frame_seq > pendingRotate.minSeq))
    ) {
      pendingRotate = {
        minSeq: event.frame_seq,
        expectedW: 0,
        expectedH: 0,
        awaitingReply: false,
      };
      applyToolbarUi();
    }
    screenEpoch += 1;
    invalidateMirrorTree(true);
  }
  if (event.kind === "action" && event.source === "panel" && event.cmd === "touch") {
    const ok = !event.status || event.status === "ok";
    if (!ok) {
      if (typeof event.x === "number" && typeof event.y === "number") ripple(event);
      addEvent(event, kind);
      if (event.phase === "up" || event.phase === "cancel") resetPanelTouchState();
      return;
    }
    if (event.phase === "down") {
      const evTs = event.ts_ms || Date.now();
      if (panelTouchState.active > 0 && panelTouchState.startTs > 0 && (evTs - panelTouchState.startTs) > 30000) {
        panelTouchState.active = 0;
        panelTouchState.maxPointers = 0;
        panelTouchState.startTs = 0;
        panelTouchState.gesture = null;
      }
      panelTouchState.active += 1;
      if (panelTouchState.active === 1) {
        panelTouchState.maxPointers = 1;
        panelTouchState.startX = typeof event.x === "number" ? event.x : 0;
        panelTouchState.startY = typeof event.y === "number" ? event.y : 0;
        panelTouchState.startTs = evTs;
        panelTouchState.gesture = typeof event.gesture === "string" ? event.gesture : null;
      } else {
        panelTouchState.maxPointers = Math.max(panelTouchState.maxPointers, panelTouchState.active);
        if (typeof event.gesture === "string" && !panelTouchState.gesture) {
          panelTouchState.gesture = event.gesture;
        }
      }
      return;
    }
    if (event.phase === "up") {
      panelTouchState.active = Math.max(0, panelTouchState.active - 1);
      if (panelTouchState.active > 0) return;
      const ex = typeof event.x === "number" ? event.x : panelTouchState.startX;
      const ey = typeof event.y === "number" ? event.y : panelTouchState.startY;
      const hasStart = panelTouchState.startTs > 0;
      const sx = hasStart ? panelTouchState.startX : ex;
      const sy = hasStart ? panelTouchState.startY : ey;
      const dt = hasStart ? Math.max(0, (event.ts_ms || Date.now()) - panelTouchState.startTs) : 0;
      const dist = Math.hypot(ex - sx, ey - sy);
      const producerGesture = (typeof event.gesture === "string" ? event.gesture : null)
        || panelTouchState.gesture;
      let gestureCmd = "tap";
      if (panelTouchState.maxPointers >= 2 || producerGesture === "pinch") {
        gestureCmd = "pinch";
      } else if (producerGesture === "scroll") {
        gestureCmd = "scroll";
      } else if (dist >= 24) {
        gestureCmd = "drag";
      } else if (dt >= 450) {
        gestureCmd = "long-press";
      }
      panelTouchState.startTs = 0;
      panelTouchState.maxPointers = 0;
      panelTouchState.gesture = null;
      const summary = Object.assign({}, event, { cmd: gestureCmd });
      if (gestureCmd === "drag" || gestureCmd === "scroll" || gestureCmd === "pinch") {
        summary.x = sx;
        summary.y = sy;
        summary.x2 = ex;
        summary.y2 = ey;
      } else {
        summary.x = ex;
        summary.y = ey;
      }
      if (typeof summary.x === "number" && typeof summary.y === "number") {
        ripple(summary);
      }
      addEvent(summary, kind);
      scheduleTreeRefresh(300);
      return;
    }
    if (event.phase === "cancel") {
      resetPanelTouchState();
      addEvent(Object.assign({}, event, { cmd: "touch cancel" }), kind);
      return;
    }
  }
  if (isTreeRead(event)) return;
  if (event.kind === "action" && typeof event.x === "number" && typeof event.y === "number") {
    ripple(event);
  }
  addEvent(event, kind);
  if (event.kind === "action") {
    scheduleTreeRefresh(300);
  }
}

function ripple(event) {
  const p1 = displayToOverlayPx({ x: event.x, y: event.y });
  if (!p1) return;
  const ok = !event.status || event.status === "ok";
  const srcCls = event.source === "panel" ? " panel" : "";
  const hasEnd = typeof event.x2 === "number" && typeof event.y2 === "number";
  const p2 = hasEnd ? displayToOverlayPx({ x: event.x2, y: event.y2 }) : null;
  const isPath = p2 && Math.hypot(p2.x - p1.x, p2.y - p1.y) >= 12;

  if (isPath) {
    const color = !ok ? "#f85149" : (event.source === "panel" ? "#3fb950" : "#4f9cf9");
    const line = svgEl("line", {
      x1: p1.x.toFixed(1),
      y1: p1.y.toFixed(1),
      x2: p2.x.toFixed(1),
      y2: p2.y.toFixed(1),
      stroke: color,
      "stroke-width": "3",
      "stroke-linecap": "round",
      "stroke-opacity": "0.85",
    });
    gestureSvg.appendChild(line);
    requestAnimationFrame(() => line.classList.add("trail-fade"));
    setTimeout(() => line.remove(), 900);
  }

  const endPx = isPath ? p2 : p1;
  const dot = el("div", "ripple" + srcCls + (ok ? "" : " bad"));
  dot.style.left = endPx.x + "px";
  dot.style.top = endPx.y + "px";
  overlay.appendChild(dot);
  const srcPrefix = event.source ? event.source + " " : "";
  const coordText = isPath
    ? (event.x + "," + event.y + " → " + event.x2 + "," + event.y2)
    : (event.x + "," + event.y);
  const tag = el("div", "rip-tag", srcPrefix + (event.cmd || "tap") + " " + coordText
    + (ok ? "" : " · " + event.status));
  tag.style.left = endPx.x + "px";
  tag.style.top = endPx.y + "px";
  overlay.appendChild(tag);
  setTimeout(() => { dot.remove(); tag.remove(); }, 1200);
}

/// Prepends one timeline row: who, what and its result, when, then the details.
/// A repeat of the newest row raises that row's count instead.
function addEvent(event, kind) {
  const item = el("li");
  const stamp = new Date(event.ts_ms || Date.now());
  const source = event.source || (kind === "activity" ? "app" : (event.kind === "lifecycle" ? "raydo" : ""));
  item.appendChild(el("span", "src" + (source ? " " + source : ""), EVENT_SOURCES[source] || source));
  const what = el("div", "what");
  const label = event.cmd || event.kind || kind;
  what.appendChild(el("span", "cmd", EVENT_LABELS[label] || String(label).replace(/_/g, " ")));
  if (event.status) {
    const tone = kind === "capability_prompt" ? "" : (event.status === "ok" ? "ok" : "bad");
    what.appendChild(el("span", "st " + tone, event.status));
  }
  const details = [];
  if (typeof event.x === "number" && typeof event.y === "number") {
    details.push(event.x + ", " + event.y
      + (typeof event.x2 === "number" ? " → " + event.x2 + ", " + event.y2 : ""));
  }
  if (event.key !== undefined && event.key !== null) {
    const kname = KEY_NAMES[event.key];
    details.push(kname ? kname + " (" + event.key + ")" : String(event.key));
  }
  if (event.text) details.push("“" + event.text + "”");
  if (event.note) details.push(event.note);
  if (event.activity && event.kind === "activity") details.push(event.activity);
  if (details.length) what.appendChild(el("span", "txt", details.join(" · ")));
  item.appendChild(what);
  const time = stamp.toLocaleTimeString([], { hour12: false });
  item.appendChild(el("span", "t", time));
  item._sig = JSON.stringify([source, label, event.status, details]);
  const newest = eventsList.children[0];
  if (newest && newest._sig === item._sig) {
    newest._count = (newest._count || 1) + 1;
    newest.children[1].children[0].textContent = what.children[0].textContent + " ×" + newest._count;
    newest.children[2].textContent = time;
    return;
  }
  eventsList.prepend(item);
  while (eventsList.children.length > 40) eventsList.lastChild.remove();
}

// ---- Mirror DOM (native T3 Code & Paseo support) + Built-in Annotate UI ----

function isInsideElement(node, ancestor) {
  let cur = node;
  while (cur) {
    if (cur === ancestor) return true;
    cur = cur.parentNode;
  }
  return false;
}

function isEditableElement(node) {
  if (!node) return false;
  const tag = node.tagName;
  return tag === "TEXTAREA" || tag === "INPUT" || tag === "SELECT" || !!node.isContentEditable;
}

function parseBounds(raw) {
  if (!raw) return null;
  let l, t, r, b;
  if (Array.isArray(raw) && raw.length === 4) {
    [l, t, r, b] = raw.map(Number);
  } else if (typeof raw === "string") {
    const m = raw.match(/^\[\s*(-?\d+)\s*,\s*(-?\d+)\s*\]\[\s*(-?\d+)\s*,\s*(-?\d+)\s*\]$/)
      || raw.match(/^\[\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\]$/);
    if (!m) return null;
    l = Number(m[1]);
    t = Number(m[2]);
    r = Number(m[3]);
    b = Number(m[4]);
  } else if (typeof raw === "object" && typeof raw.left === "number") {
    l = raw.left; t = raw.top; r = raw.right; b = raw.bottom;
  } else {
    return null;
  }
  if (![l, t, r, b].every(Number.isFinite) || r <= l || b <= t) return null;
  return [Math.round(l), Math.round(t), Math.round(r), Math.round(b)];
}

function shortClassName(cls) {
  if (!cls) return "View";
  const str = String(cls);
  const dot = str.lastIndexOf(".");
  return dot >= 0 ? str.slice(dot + 1) : str;
}

function shortResourceId(rid) {
  if (!rid) return "";
  const str = String(rid);
  const slash = str.indexOf(":id/");
  return slash >= 0 ? str.slice(slash + 4) : str;
}

function trimSnippet(s, maxLen) {
  if (!s) return "";
  const clean = String(s).replace(/\s+/g, " ").trim();
  if (!clean) return "";
  return clean.length > maxLen ? clean.slice(0, maxLen - 1) + "…" : clean;
}

function mirrorClassToken(cls) {
  const raw = shortClassName(cls).replace(/[^A-Za-z0-9_-]+/g, "_").replace(/^_+/, "");
  return raw && /^[A-Za-z_]/.test(raw) ? raw : "View";
}

function androidRoleForClass(cls) {
  const name = shortClassName(cls);
  if (/EditText|AutoCompleteTextView|SearchAutoComplete/i.test(name)) return "textbox";
  if (/CheckBox|CheckedTextView/i.test(name)) return "checkbox";
  if (/Switch/i.test(name)) return "switch";
  if (/RadioButton/i.test(name)) return "radio";
  if (/Button$/i.test(name)) return "button";
  if (/ImageView/i.test(name)) return "img";
  if (/SeekBar|Slider/i.test(name)) return "slider";
  if (/ProgressBar/i.test(name)) return "progressbar";
  if (/Spinner/i.test(name)) return "combobox";
  if (/RecyclerView|ListView|GridView/i.test(name)) return "list";
  if (/TabLayout|TabWidget/i.test(name)) return "tablist";
  if (/WebView/i.test(name)) return "document";
  return "";
}

function setAttrIfChanged(el, name, val) {
  if (val === undefined || val === null || val === "") {
    if (el.hasAttribute ? el.hasAttribute(name) : (el.attrs && el.attrs.has(name))) {
      if (el.removeAttribute) el.removeAttribute(name);
      else if (el.attrs) el.attrs.delete(name);
    }
    return;
  }
  const str = String(val);
  const cur = el.getAttribute ? el.getAttribute(name) : (el.attrs ? el.attrs.get(name) : null);
  if (cur !== str) el.setAttribute(name, str);
}

function formatMirrorAriaLabel(n) {
  const parts = [shortClassName(n.class)];
  const safeText = n.password ? "" : trimSnippet(n.text, 60);
  const labelText = safeText || trimSnippet(n.content_desc, 60) || n.name || "";
  if (labelText) parts.push('"' + labelText + '"');
  if (n.url) parts.push(n.url);
  if (n.resource_id) parts.push("(id: " + shortResourceId(n.resource_id) + ")");
  if (n.test_id) parts.push("(testid: " + n.test_id + ")");
  if (n.bounds) parts.push("[" + n.bounds.join(",") + "]");
  if (n.activity) parts.push("@ " + n.activity);
  return parts.join(" ");
}

function formatNodeSummary(n) {
  if (!n) return "";
  const parts = [shortClassName(n.class)];
  if (n.resource_id) parts.push("#" + shortResourceId(n.resource_id));
  if (n.test_id) parts.push("testid=" + n.test_id);
  const txt = trimSnippet(n.text, 44) || trimSnippet(n.content_desc, 44) || trimSnippet(n.name, 44);
  if (txt) parts.push('"' + txt + '"');
  if (n.url) parts.push(n.url);
  const b = parseBounds(n.bounds);
  if (b) parts.push("[" + b.join(",") + "]");
  return parts.join(" · ");
}

function snapshotNode(n) {
  const out = {
    class: n.class || "",
    bounds: n.bounds,
    clickable: !!n.clickable,
  };
  if (n.resource_id) out.resource_id = n.resource_id;
  const tid = n.test_id || n.annot_test_id || "";
  if (tid) out.test_id = tid;
  if (n.text) out.text = trimSnippet(n.text, 200);
  if (n.content_desc) out.content_desc = trimSnippet(n.content_desc, 200);
  if (n.kind) out.kind = n.kind;
  if (n.url) out.url = n.url;
  if (n.window) out.window = n.window;
  return out;
}

function currentDisplaySize() {
  const dw = (mirrorTreeValid && mirrorMeta.display.w) || display.w || frameSize.w || frame.width || 1080;
  const dh = (mirrorTreeValid && mirrorMeta.display.h) || display.h || frameSize.h || frame.height || 2400;
  return { w: dw, h: dh };
}

function currentActivityName() {
  if (liveActivity) return liveActivity;
  if (current && current.activity) return current.activity;
  if (mirrorTreeValid && mirrorMeta.activity) return mirrorMeta.activity;
  const shown = $("dactivity").textContent;
  return shown && shown !== "-" ? shown : "";
}

// Registry snapshots (the sessions poll and the stream's "state" message) carry
// no observation order and are written after the event is published, so while the
// event stream has no gap they only fill in what it has not reported.
function applySnapshotActivity(act, triggerInvalidate) {
  if (activityFromStream) {
    if (current) current.activity = liveActivity;
    return;
  }
  setLiveActivity(act, triggerInvalidate);
}

function applyStreamActivity(act) {
  if (typeof act !== "string" || !act.trim()) return;
  setLiveActivity(act, true);
  activityFromStream = true;
}

function setLiveActivity(act, triggerInvalidate) {
  const next = typeof act === "string" ? act.trim() : "";
  if (!next) return false;
  const changed = next !== liveActivity;
  liveActivity = next;
  if (current) current.activity = next;
  $("dactivity").textContent = next;
  if (changed) {
    screenEpoch += 1;
    if (triggerInvalidate) {
      invalidateMirrorTree(true);
    }
  }
  return changed;
}

function flattenTreeNodes(tree, activity, pkg, disp) {
  const out = [];
  if (!tree) return out;
  const roots = Array.isArray(tree.nodes)
    ? tree.nodes
    : (Array.isArray(tree) ? tree : (typeof tree === "object" ? [tree] : []));
  const dw = (disp && disp.w) || currentDisplaySize().w;
  const dh = (disp && disp.h) || currentDisplaySize().h;
  const MAX_MIRROR_NODES = 1500;
  const keyCounts = new Map();

  function walk(node, depth, parentPath, siblingIdx, windowZ, inheritedTestId) {
    if (!node || typeof node !== "object" || out.length >= MAX_MIRROR_NODES) return false;
    if (node.visible === false) return false;
    const nodePath = parentPath ? parentPath + "/" + siblingIdx : String(siblingIdx);
    const b = parseBounds(node.visible_bounds) || parseBounds(node.bounds);
    const onScreen = b && b[2] > 0 && b[3] > 0 && b[0] < dw && b[1] < dh;
    const clamped = onScreen
      ? [
          Math.max(0, Math.min(dw, b[0])),
          Math.max(0, Math.min(dh, b[1])),
          Math.max(0, Math.min(dw, b[2])),
          Math.max(0, Math.min(dh, b[3])),
        ]
      : null;
    const valid = clamped && clamped[2] > clamped[0] && clamped[3] > clamped[1];
    let annotTid = inheritedTestId || "";
    let rec = null;
    if (valid) {
      const cls = typeof node.class === "string" ? node.class : "";
      const rid = typeof node.resource_id === "string" ? node.resource_id : "";
      const tid = typeof node.test_id === "string" ? node.test_id : "";
      annotTid = tid || inheritedTestId || "";
      const win = (typeof node.window_id === "string" && node.window_id)
        ? node.window_id
        : (typeof node.window === "string" ? node.window : "");
      const keyId = rid || tid;
      const baseKey = keyId ? (win + "|" + cls + "|id:" + keyId) : (win + "|" + nodePath + "|" + cls);
      const occ = keyCounts.get(baseKey) || 0;
      keyCounts.set(baseKey, occ + 1);
      const isPassword = !!node.password;
      rec = {
        root: windowZ,
        key: occ === 0 ? baseKey : (baseKey + "#" + occ),
        class: cls,
        resource_id: rid,
        test_id: tid,
        annot_test_id: annotTid,
        text: isPassword ? "" : (typeof node.text === "string" ? node.text.trim() : ""),
        password: isPassword,
        content_desc: typeof node.content_desc === "string" ? node.content_desc.trim() : "",
        bounds: clamped,
        clickable: !!node.clickable,
        scrollable: !!node.scrollable,
        window: typeof node.window === "string" ? node.window : "",
        activity: activity || "",
        package: (typeof node.package === "string" && node.package) ? node.package : (pkg || ""),
        depth,
        order: out.length,
        isLeaf: true,
      };
      out.push(rec);
      if (!isPassword && Array.isArray(node.text_boxes)) {
        let paragraphIdx = 0;
        let linkIdx = 0;
        for (const box of node.text_boxes) {
          if (!box || typeof box !== "object") continue;
          const kind = box.kind === "paragraph" ? "paragraph" : (box.kind === "link" ? "link" : "");
          if (!kind) continue;
          if (kind === "paragraph" && paragraphIdx >= 64) continue;
          if (kind === "link" && linkIdx >= 64) continue;
          const rawBox = parseBounds(box.bounds);
          if (!rawBox) continue;
          const left = Math.max(rec.bounds[0], Math.max(0, Math.min(dw, rawBox[0])));
          const top = Math.max(rec.bounds[1], Math.max(0, Math.min(dh, rawBox[1])));
          const right = Math.min(rec.bounds[2], Math.min(dw, rawBox[2]));
          const bottom = Math.min(rec.bounds[3], Math.min(dh, rawBox[3]));
          if (!(right > left && bottom > top)) continue;
          if (out.length >= MAX_MIRROR_NODES) break;
          const boxRec = {
            root: windowZ,
            key: rec.key + "/~" + kind + "/" + (kind === "paragraph" ? paragraphIdx : linkIdx),
            class: cls,
            resource_id: rid,
            test_id: tid,
            annot_test_id: annotTid,
            text: typeof box.text === "string" ? box.text.trim() : "",
            password: false,
            content_desc: "",
            bounds: [left, top, right, bottom],
            clickable: kind === "link",
            scrollable: false,
            window: rec.window,
            activity: rec.activity,
            package: rec.package,
            depth: depth + (kind === "link" ? 2 : 1),
            order: out.length,
            isLeaf: true,
            kind,
          };
          if (typeof box.url === "string" && box.url.trim()) boxRec.url = box.url.trim();
          out.push(boxRec);
          if (kind === "paragraph") paragraphIdx += 1;
          else linkIdx += 1;
          rec.isLeaf = false;
        }
      }
    }
    let anyVisibleChild = false;
    if (Array.isArray(node.children)) {
      for (let i = 0; i < node.children.length; i++) {
        if (walk(node.children[i], depth + 1, nodePath, i, windowZ, annotTid)) anyVisibleChild = true;
      }
    }
    if (rec && anyVisibleChild) rec.isLeaf = false;
    return valid || anyVisibleChild;
  }

  for (let i = 0; i < roots.length; i++) {
    walk(roots[i], 0, "", i, roots[i] && typeof roots[i].window_z === "number" ? roots[i].window_z : i, "");
  }
  return tidyMirrorNodes(out);
}

function boundsInside(inner, outer) {
  return inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3];
}

function boundsArea(b) {
  return (b[2] - b[0]) * (b[3] - b[1]);
}

// Turns the raw tree into what a person sees: hidden parts of embedded views
// are cut at their Compose scroll area, buttons get the name of the label they
// contain. Views behind later content (a closed side menu, a lower screen) and
// wrappers that draw nothing of their own are dropped.
function tidyMirrorNodes(nodes) {
  const isEmbedded = (n) => shortClassName(n.class) === "ViewFactoryHolder";
  for (let i = 0; i < nodes.length; i++) {
    if (!isEmbedded(nodes[i])) continue;
    const holder = nodes[i].bounds.slice();
    let area = null;
    for (const s of nodes) {
      if (!s.scrollable && !/ScrollView$/.test(s.class)) continue;
      const b = s.bounds;
      if (s.root !== nodes[i].root || holder[0] < b[0] || holder[2] > b[2]) continue;
      if (holder[1] >= b[3] || holder[3] <= b[1] || boundsInside(holder, b)) continue;
      if (!area || boundsArea(b) < boundsArea(area)) area = b;
    }
    if (!area) continue;
    for (let j = i; j < nodes.length && (j === i || nodes[j].depth > nodes[i].depth); j++) {
      const b = nodes[j].bounds;
      nodes[j].bounds = [b[0], Math.max(b[1], area[1]), b[2], Math.min(b[3], area[3])];
    }
  }
  const { w: dw, h: dh } = currentDisplaySize();
  const covers = [];
  for (let i = 0; i < nodes.length; i++) {
    if (boundsArea(nodes[i].bounds) * 4 < dw * dh) continue;
    let content = false;
    for (let j = i; j < nodes.length && (j === i || nodes[j].depth > nodes[i].depth); j++) {
      if (nodes[j].text || nodes[j].content_desc || nodes[j].clickable) content = true;
    }
    if (!content) continue;
    const above = new Set();
    let depth = nodes[i].depth;
    for (let j = i - 1; j >= 0 && depth > 0; j--) {
      if (nodes[j].depth < depth) {
        above.add(j);
        depth = nodes[j].depth;
      }
    }
    covers.push({ i, above, bounds: nodes[i].bounds, root: nodes[i].root });
  }
  const windows = nodes.filter((n) => n.depth === 0);
  const behindWindow = (n) => {
    const x = (n.bounds[0] + n.bounds[2]) / 2;
    const y = (n.bounds[1] + n.bounds[3]) / 2;
    return n.depth > 0 && boundsArea(n.bounds) * 2 < dw * dh && windows.some((w) => w.root > n.root &&
      x >= w.bounds[0] && x < w.bounds[2] && y >= w.bounds[1] && y < w.bounds[3]);
  };
  const shown = nodes.filter((n, i) => n.bounds[3] > n.bounds[1] && !behindWindow(n) &&
    !covers.some((c) => c.i > i && c.root === n.root && !c.above.has(i) && boundsInside(n.bounds, c.bounds)));
  const isButton = (n) => androidRoleForClass(n.class) === "button";
  const labels = shown.filter((n) => (n.text || n.content_desc) && !n.kind);
  for (const n of shown) {
    if (n.password || n.text || n.content_desc || !(n.clickable || isButton(n))) continue;
    if (n.scrollable || boundsArea(n.bounds) > 400000) continue;
    const inside = labels.filter((l) => l.root === n.root && boundsInside(l.bounds, n.bounds));
    if (inside.length > 0 && inside.length <= 4) {
      n.name = trimSnippet(inside.map((l) => l.text || l.content_desc).join(" "), 60);
    }
  }
  const buttons = shown.filter(isButton);
  const seen = new Set();
  return shown.filter((n) => {
    const covered = buttons.some((b) => b !== n && b.root === n.root && (
      (!n.clickable && !isButton(n) && b.name && (n.isLeaf || !(n.text || n.content_desc || n.resource_id || n.test_id)) && boundsInside(n.bounds, b.bounds)) ||
      (!n.text && !n.content_desc && !n.resource_id && !n.test_id && boundsInside(b.bounds, n.bounds) && boundsArea(b.bounds) * 2 > boundsArea(n.bounds))
    ));
    if (covered) return false;
    if (n.text || n.content_desc || n.resource_id || n.test_id || n.clickable || n.scrollable || isButton(n)) return true;
    if (shortClassName(n.class) === "View" && n.depth > 0) return false;
    const place = n.root + ":" + n.bounds.join(",");
    if (seen.has(place)) return false;
    seen.add(place);
    return true;
  });
}

function positionMirrorDom() {
  if (!mirrorDom || !screenWrap) return;
  const imgRect = renderedImageRect();
  const wrapRect = screenWrap.getBoundingClientRect();
  if (imgRect.width > 0 && imgRect.height > 0 && wrapRect.width > 0 && wrapRect.height > 0) {
    mirrorDom.style.left = (imgRect.left - wrapRect.left).toFixed(2) + "px";
    mirrorDom.style.top = (imgRect.top - wrapRect.top).toFixed(2) + "px";
    mirrorDom.style.width = imgRect.width.toFixed(2) + "px";
    mirrorDom.style.height = imgRect.height.toFixed(2) + "px";
  }
  renderAnnotOverlay();
}

function renderMirrorDom() {
  if (!mirrorDom) return;
  positionMirrorDom();
  if (!mirrorTreeValid || !mirrorNodes.length) {
    mirrorElByKey.clear();
    mirrorDom.textContent = "";
    return;
  }
  const { w: dw, h: dh } = currentDisplaySize();
  if (!(dw > 0 && dh > 0)) {
    mirrorElByKey.clear();
    mirrorDom.textContent = "";
    return;
  }
  const zOrder = mirrorNodes.map((n, idx) => ({
    idx,
    area: (n.bounds[2] - n.bounds[0]) * (n.bounds[3] - n.bounds[1]),
    depth: n.depth,
    order: n.order,
    root: n.root,
  }));
  zOrder.sort((a, b) => {
    if (a.root !== b.root) return a.root - b.root;
    if (a.area !== b.area) return b.area - a.area;
    if (a.depth !== b.depth) return a.depth - b.depth;
    return a.order - b.order;
  });
  const zRanks = new Array(mirrorNodes.length);
  for (let i = 0; i < zOrder.length; i++) {
    zRanks[zOrder[i].idx] = i + 1;
  }

  const nextKeys = new Set();
  const desired = new Array(mirrorNodes.length);
  for (let i = 0; i < mirrorNodes.length; i++) {
    const n = mirrorNodes[i];
    nextKeys.add(n.key);
    let div = mirrorElByKey.get(n.key);
    if (!div) {
      div = document.createElement("div");
      mirrorElByKey.set(n.key, div);
    }
    const clsToken = mirrorClassToken(n.class);
    if (div._acosCls !== clsToken || !div.classList.contains("raydo-mirror-node")) {
      const prev = div._acosCls;
      if (prev && prev !== clsToken && prev !== "raydo-mirror-node") {
        div.classList.remove(prev);
      }
      const extras = [];
      if (div.className) {
        for (const tok of String(div.className).split(/\s+/)) {
          if (tok && tok !== prev && tok !== clsToken && tok !== "raydo-mirror-node") {
            extras.push(tok);
          }
        }
      }
      div.className = [clsToken, "raydo-mirror-node"].concat(extras).join(" ");
      div.classList.add(clsToken, "raydo-mirror-node");
      div._acosCls = clsToken;
    }
    const [l, t, r, b] = n.bounds;
    const left = ((l / dw) * 100).toFixed(4) + "%";
    const top = ((t / dh) * 100).toFixed(4) + "%";
    const width = (((r - l) / dw) * 100).toFixed(4) + "%";
    const height = (((b - t) / dh) * 100).toFixed(4) + "%";
    const zIndex = String(zRanks[i]);
    if (div.style.left !== left) div.style.left = left;
    if (div.style.top !== top) div.style.top = top;
    if (div.style.width !== width) div.style.width = width;
    if (div.style.height !== height) div.style.height = height;
    if (div.style.zIndex !== zIndex) div.style.zIndex = zIndex;

    setAttrIfChanged(div, "data-raydo-node", "1");
    setAttrIfChanged(div, "data-android-class", n.class);
    setAttrIfChanged(div, "data-resource-id", n.resource_id);
    setAttrIfChanged(div, "data-testid", n.test_id || n.resource_id);
    const role = n.kind === "link" ? "link" : (n.kind === "paragraph" ? "paragraph" : androidRoleForClass(n.class));
    setAttrIfChanged(div, "role", role);
    setAttrIfChanged(div, "data-kind", n.kind || "");
    setAttrIfChanged(div, "data-url", n.url || "");
    setAttrIfChanged(div, "data-text", n.password ? "" : trimSnippet(n.text, 120));
    setAttrIfChanged(div, "data-content-desc", trimSnippet(n.content_desc, 120));
    setAttrIfChanged(div, "data-bounds", "[" + n.bounds.join(",") + "]");
    setAttrIfChanged(div, "data-clickable", String(!!n.clickable));
    setAttrIfChanged(div, "data-activity", n.activity);
    setAttrIfChanged(div, "data-package", n.package);
    setAttrIfChanged(div, "aria-label", formatMirrorAriaLabel(n));
    div._acosNode = n;
    desired[i] = div;
  }

  for (const [key, div] of mirrorElByKey.entries()) {
    if (!nextKeys.has(key)) {
      div.remove();
      mirrorElByKey.delete(key);
    }
  }
  for (let i = 0; i < desired.length; i++) {
    const want = desired[i];
    const actual = mirrorDom.children[i] || null;
    if (actual !== want) {
      mirrorDom.insertBefore(want, actual);
    }
  }
}

function isMirrorFetchInFlight() {
  return mirrorFetchCtrl !== null && mirrorFetchGen === mirrorGeneration;
}

function cancelMirrorFetch() {
  mirrorGeneration += 1;
  if (mirrorFetchTimer) {
    clearTimeout(mirrorFetchTimer);
    mirrorFetchTimer = null;
  }
  mirrorFetchDeadline = 0;
  if (mirrorFetchCtrl) {
    try { mirrorFetchCtrl.abort(); } catch (_) {}
    mirrorFetchCtrl = null;
  }
  mirrorFetchGen = 0;
  mirrorFetchPending = false;
}

function invalidateMirrorTree(triggerRefresh) {
  mirrorTreeValid = false;
  mirrorNodes = [];
  mirrorElByKey.clear();
  mirrorMeta = {
    activity: "",
    package: (current && current.package) || "",
    display: { w: 0, h: 0 },
  };
  hoveredMirrorNode = null;
  if (mirrorDom) mirrorDom.textContent = "";
  renderAnnotOverlay();
  if (triggerRefresh && current && !sessionEnded && canReadTree(current)) {
    cancelMirrorFetch();
    scheduleTreeRefresh(0, true);
  }
}

function resetMirrorDom() {
  cancelMirrorFetch();
  mirrorTreeValid = false;
  mirrorNodes = [];
  mirrorElByKey.clear();
  mirrorMeta = { activity: "", package: "", display: { w: 0, h: 0 } };
  lastTreeFrameSeq = -1;
  hoveredMirrorNode = null;
  if (mirrorDom) mirrorDom.textContent = "";
}

function scheduleTreeRefresh(delayMs, urgent) {
  if (!current || sessionEnded || !canReadTree(current)) return;
  const wait = Math.max(0, typeof delayMs === "number" ? delayMs : 300);
  const desiredAt = Date.now() + wait;
  if (mirrorFetchTimer) {
    // Coalesce pending refreshes without pushing an already-scheduled deadline
    // later (prevents 10+ fps frames from starving tree updates). Urgent
    // triggers (activity/orientation change) may pull the deadline forward.
    if (!urgent || desiredAt >= mirrorFetchDeadline) {
      return;
    }
    clearTimeout(mirrorFetchTimer);
    mirrorFetchTimer = null;
  }
  mirrorFetchDeadline = desiredAt;
  mirrorFetchTimer = setTimeout(() => {
    mirrorFetchTimer = null;
    mirrorFetchDeadline = 0;
    fetchTreeNow();
  }, wait);
}

async function fetchTreeNow() {
  if (!current || sessionEnded || !canReadTree(current)) return;
  if (isMirrorFetchInFlight()) {
    mirrorFetchPending = true;
    return;
  }
  const sid = current.session_id;
  const gen = mirrorGeneration;
  const epochAtStart = screenEpoch;
  const g = (typeof currentGuestGen === "number" && currentGuestGen > 0) ? currentGuestGen : null;
  const seqAtStart = lastFrameSeq;
  const ctrl = new AbortController();
  mirrorFetchCtrl = ctrl;
  mirrorFetchGen = gen;
  let staleEpoch = false;
  try {
    const path = "/api/tree/" + encodeURIComponent(sid)
      + (g !== null ? "?g=" + encodeURIComponent(g) : "");
    const resp = await fetch(auth(path), { cache: "no-store", signal: ctrl.signal });
    if (ctrl.signal.aborted || mirrorGeneration !== gen || !current || current.session_id !== sid || sessionEnded) return;
    if (resp.status === 409) {
      markSessionEnded(sid);
      return;
    }
    if (!resp.ok) return;
    const data = await resp.json();
    if (ctrl.signal.aborted || mirrorGeneration !== gen || !current || current.session_id !== sid || sessionEnded) return;
    if (!data || !data.ok) return;
    if (screenEpoch !== epochAtStart) {
      staleEpoch = true;
      return;
    }
    const treeAct = (typeof data.activity === "string" && data.activity.trim()) ? data.activity.trim() : "";
    // Never overwrite a newer live activity from the event stream, and reject
    // a lagging tree response whose activity no longer matches liveActivity.
    if (liveActivity && treeAct && treeAct !== liveActivity) {
      staleEpoch = true;
      return;
    }
    const act = liveActivity || treeAct;
    const pkg = (typeof data.package === "string" && data.package) ? data.package : ((current && current.package) || "");
    const disp = (data.display && data.display.w > 0 && data.display.h > 0)
      ? { w: data.display.w, h: data.display.h }
      : { w: display.w || frameSize.w || 0, h: display.h || frameSize.h || 0 };
    if (frameSize.w > 0 && frameSize.h > 0 && disp.w > 0 && disp.h > 0 &&
        ((disp.w < disp.h) !== (frameSize.w < frameSize.h))) {
      staleEpoch = true;
      return;
    }
    // Hit testing maps pointers into the live display, so a tree measured in any
    // other size waits until the two agree.
    const liveW = display.w || frameSize.w || 0;
    const liveH = display.h || frameSize.h || 0;
    if (liveW > 0 && liveH > 0 && disp.w > 0 && disp.h > 0 && (disp.w !== liveW || disp.h !== liveH)) {
      invalidateMirrorTree(false);
      mirrorFetchPending = true;
      return;
    }
    lastTreeFrameSeq = seqAtStart;
    mirrorMeta = { activity: act, package: pkg, display: disp };
    if (!liveActivity && treeAct) {
      $("dactivity").textContent = treeAct;
    }
    mirrorNodes = flattenTreeNodes(data.tree, act, pkg, disp);
    mirrorTreeValid = true;
    renderMirrorDom();
  } catch (_) {
    // Tree fetch is best-effort; ignore aborts and transient disconnects.
  } finally {
    if (mirrorFetchCtrl === ctrl && mirrorFetchGen === gen) {
      mirrorFetchCtrl = null;
      mirrorFetchGen = 0;
      if ((mirrorFetchPending || staleEpoch) && mirrorGeneration === gen && current && current.session_id === sid && !sessionEnded && canReadTree(current)) {
        mirrorFetchPending = false;
        scheduleTreeRefresh(staleEpoch ? 100 : 300, staleEpoch);
      }
    }
  }
}

function findDeepestNodeAt(pt) {
  if (!pt || !mirrorTreeValid || !mirrorNodes.length) return null;
  const hits = [];
  for (let i = mirrorNodes.length - 1; i >= 0; i--) {
    const n = mirrorNodes[i];
    const [l, t, r, b] = n.bounds;
    if (pt.x >= l && pt.x <= r && pt.y >= t && pt.y <= b) {
      hits.push(n);
    }
  }
  if (!hits.length) return null;
  hits.sort((a, b) => {
    if (a.root !== b.root) return b.root - a.root;
    const areaA = (a.bounds[2] - a.bounds[0]) * (a.bounds[3] - a.bounds[1]);
    const areaB = (b.bounds[2] - b.bounds[0]) * (b.bounds[3] - b.bounds[1]);
    if (areaA !== areaB) return areaA - areaB;
    if (a.depth !== b.depth) return b.depth - a.depth;
    return b.order - a.order;
  });
  return hits[0];
}

function findNodesIntersecting(rect) {
  if (!rect || !mirrorTreeValid || !mirrorNodes.length) return [];
  const [rl, rt, rr, rb] = rect;
  const { w: dw, h: dh } = currentDisplaySize();
  const screenArea = Math.max(1, dw * dh);
  const matches = [];
  for (const n of mirrorNodes) {
    const [l, t, r, b] = n.bounds;
    if (r <= rl || l >= rr || b <= rt || t >= rb) continue;
    const ix = Math.max(0, Math.min(r, rr) - Math.max(l, rl));
    const iy = Math.max(0, Math.min(b, rb) - Math.max(t, rt));
    const interArea = ix * iy;
    if (interArea <= 0) continue;
    const nodeArea = Math.max(1, (r - l) * (b - t));
    const meaningful = !!(n.clickable || n.resource_id || n.test_id || n.text || n.content_desc || n.isLeaf);
    matches.push({
      node: n,
      nodeArea,
      interRatio: interArea / nodeArea,
      meaningful,
      isFullScreenContainer: !meaningful && (nodeArea / screenArea) > 0.85,
    });
  }
  if (!matches.length) return [];
  const filtered = matches.some((m) => !m.isFullScreenContainer)
    ? matches.filter((m) => !m.isFullScreenContainer)
    : matches;
  filtered.sort((a, b) => {
    if (a.meaningful !== b.meaningful) return a.meaningful ? -1 : 1;
    if (a.node.clickable !== b.node.clickable) return a.node.clickable ? -1 : 1;
    if (a.node.isLeaf !== b.node.isLeaf) return a.node.isLeaf ? -1 : 1;
    if (a.nodeArea !== b.nodeArea) return a.nodeArea - b.nodeArea;
    return b.node.depth - a.node.depth;
  });
  return filtered.slice(0, 16).map((m) => snapshotNode(m.node));
}

function displayRectToOverlay(bounds) {
  const b = parseBounds(bounds);
  if (!b) return null;
  const p1 = displayToOverlayPx({ x: b[0], y: b[1] });
  const p2 = displayToOverlayPx({ x: b[2], y: b[3] });
  if (!p1 || !p2) return null;
  return {
    left: Math.min(p1.x, p2.x),
    top: Math.min(p1.y, p2.y),
    width: Math.max(2, Math.abs(p2.x - p1.x)),
    height: Math.max(2, Math.abs(p2.y - p1.y)),
  };
}

function clearAnnotLayer() {
  if (!annotLayer) return;
  const children = Array.from(annotLayer.children);
  for (const ch of children) {
    if (ch !== annotSvg) ch.remove();
  }
  if (annotSvg) annotSvg.textContent = "";
}

function renderAnnotOverlay() {
  if (!annotLayer) return;
  clearAnnotLayer();
  if (!current || sessionEnded) return;

  const curAct = currentActivityName();
  const curDisp = currentDisplaySize();
  // Draw persistent numbered pins for open annotations belonging to the current activity & coordinate space while annotating.
  if (annotMode) {
    for (const item of annotItems) {
      if (item.status !== "open") continue;
      if (item.activity && curAct && item.activity !== curAct) continue;
      if (item.display && item.display.w > 0 && item.display.h > 0 && curDisp.w > 0 && curDisp.h > 0) {
        if (item.display.w !== curDisp.w || item.display.h !== curDisp.h) continue;
      }
      const box = displayRectToOverlay(item.bounds);
      if (!box) continue;
      const pinBox = el("div", "annot-pin-box");
      pinBox.style.left = box.left.toFixed(1) + "px";
      pinBox.style.top = box.top.toFixed(1) + "px";
      pinBox.style.width = box.width.toFixed(1) + "px";
      pinBox.style.height = box.height.toFixed(1) + "px";
      annotLayer.appendChild(pinBox);

      const badge = el("div", "annot-pin-badge", "#" + item.id);
      badge.style.left = Math.max(10, box.left).toFixed(1) + "px";
      badge.style.top = Math.max(10, box.top).toFixed(1) + "px";
      annotLayer.appendChild(badge);
    }
  }

  // Hover inspector in Pick mode
  if (annotMode && annotTool === "pick" && !annotDraft && !annotPending && hoveredMirrorNode) {
    const box = displayRectToOverlay(hoveredMirrorNode.bounds);
    if (box) {
      const hbox = el("div", "annot-hover-box");
      hbox.style.left = box.left.toFixed(1) + "px";
      hbox.style.top = box.top.toFixed(1) + "px";
      hbox.style.width = box.width.toFixed(1) + "px";
      hbox.style.height = box.height.toFixed(1) + "px";
      annotLayer.appendChild(hbox);

      const lbl = el("div", "annot-hover-label", formatNodeSummary(hoveredMirrorNode));
      const lblTop = box.top >= 26 ? (box.top - 24) : (box.top + box.height + 4);
      lbl.style.top = Math.max(4, lblTop).toFixed(1) + "px";
      annotLayer.appendChild(lbl);
      const roomLeft = (annotLayer.clientWidth || 0) - (lbl.offsetWidth || 0) - 4;
      lbl.style.left = Math.max(4, Math.min(box.left, roomLeft > 4 ? roomLeft : box.left)).toFixed(1) + "px";
    }
  }

  // Live drag / draw draft
  if (annotDraft) {
    if (annotDraft.tool === "box" && annotDraft.bounds) {
      const box = displayRectToOverlay(annotDraft.bounds);
      if (box) {
        const dbox = el("div", "annot-draft-box");
        dbox.style.left = box.left.toFixed(1) + "px";
        dbox.style.top = box.top.toFixed(1) + "px";
        dbox.style.width = box.width.toFixed(1) + "px";
        dbox.style.height = box.height.toFixed(1) + "px";
        annotLayer.appendChild(dbox);
      }
    } else if (annotDraft.tool === "draw" && annotDraft.points.length > 1 && annotSvg) {
      const pts = [];
      for (const p of annotDraft.points) {
        const px = displayToOverlayPx(p);
        if (px) pts.push(px.x.toFixed(1) + "," + px.y.toFixed(1));
      }
      if (pts.length > 1) {
        annotSvg.appendChild(svgEl("polyline", {
          points: pts.join(" "),
          fill: "none",
          stroke: "#ff6b4a",
          "stroke-width": "3.5",
          "stroke-linecap": "round",
          "stroke-linejoin": "round",
        }));
      }
    }
  }

  // Pending selection awaiting popover comment
  if (annotPending) {
    const box = displayRectToOverlay(annotPending.bounds);
    if (box) {
      const dbox = el("div", "annot-draft-box");
      dbox.style.left = box.left.toFixed(1) + "px";
      dbox.style.top = box.top.toFixed(1) + "px";
      dbox.style.width = box.width.toFixed(1) + "px";
      dbox.style.height = box.height.toFixed(1) + "px";
      annotLayer.appendChild(dbox);
    }
    if (annotPending.strokePts && annotPending.strokePts.length > 1 && annotSvg) {
      const pts = [];
      for (const p of annotPending.strokePts) {
        const px = displayToOverlayPx(p);
        if (px) pts.push(px.x.toFixed(1) + "," + px.y.toFixed(1));
      }
      if (pts.length > 1) {
        annotSvg.appendChild(svgEl("polyline", {
          points: pts.join(" "),
          fill: "none",
          stroke: "#ff6b4a",
          "stroke-width": "3.5",
          "stroke-linecap": "round",
          "stroke-linejoin": "round",
        }));
      }
    }
  }
}

function nextAnnotationNumber() {
  let maxId = 0;
  for (const item of annotItems) {
    if (typeof item.id === "number" && item.id > maxId) maxId = item.id;
  }
  return maxId + 1;
}

function decodedBase64ByteLength(b64) {
  if (typeof b64 !== "string" || !b64.length) return 0;
  const clean = b64.replace(/\s+/g, "");
  const pad = clean.endsWith("==") ? 2 : (clean.endsWith("=") ? 1 : 0);
  return Math.max(0, Math.floor((clean.length * 3) / 4) - pad);
}

function captureFrameSnapshot() {
  if (!hasDecodedFrame()) return null;
  try {
    const snap = document.createElement("canvas");
    snap.width = frame.width;
    snap.height = frame.height;
    const ctx = snap.getContext && snap.getContext("2d");
    if (!ctx || typeof ctx.drawImage !== "function") return null;
    ctx.drawImage(frame, 0, 0);
    const disp = currentDisplaySize();
    return {
      canvas: snap,
      width: snap.width,
      height: snap.height,
      display: { w: disp.w, h: disp.h },
    };
  } catch (_) {
    return null;
  }
}

function compositeAnnotationPng(selection, badgeNum) {
  if (!selection || !selection.frameSnapshot || !selection.frameSnapshot.canvas) return null;
  const snap = selection.frameSnapshot;
  if (!(snap.width > 0 && snap.height > 0)) return null;
  try {
    const off = document.createElement("canvas");
    off.width = snap.width;
    off.height = snap.height;
    const ctx = off.getContext && off.getContext("2d");
    if (!ctx || typeof off.toDataURL !== "function") return null;
    ctx.drawImage(snap.canvas, 0, 0);

    const snapDisp = (snap.display && snap.display.w > 0 && snap.display.h > 0)
      ? snap.display
      : (selection.display && selection.display.w > 0 && selection.display.h > 0
          ? selection.display
          : { w: snap.width, h: snap.height });
    const sx = snapDisp.w > 0 ? (off.width / snapDisp.w) : 1;
    const sy = snapDisp.h > 0 ? (off.height / snapDisp.h) : 1;
    const lineW = Math.max(3, Math.round(off.width / 220));
    const b = parseBounds(selection.bounds);

    if (selection.kind === "freehand" && Array.isArray(selection.strokePts) && selection.strokePts.length > 1) {
      if (b) {
        ctx.save();
        ctx.strokeStyle = "rgba(255, 107, 74, 0.55)";
        ctx.lineWidth = Math.max(2, Math.round(lineW * 0.6));
        if (typeof ctx.setLineDash === "function") ctx.setLineDash([8, 6]);
        ctx.strokeRect(b[0] * sx, b[1] * sy, (b[2] - b[0]) * sx, (b[3] - b[1]) * sy);
        ctx.restore();
      }
      ctx.save();
      ctx.strokeStyle = "#ff6b4a";
      ctx.lineWidth = Math.max(4, Math.round(lineW * 1.4));
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.beginPath();
      for (let i = 0; i < selection.strokePts.length; i++) {
        const px = selection.strokePts[i].x * sx;
        const py = selection.strokePts[i].y * sy;
        if (i === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.stroke();
      ctx.restore();
    } else if (b) {
      const rx = b[0] * sx;
      const ry = b[1] * sy;
      const rw = Math.max(4, (b[2] - b[0]) * sx);
      const rh = Math.max(4, (b[3] - b[1]) * sy);
      ctx.save();
      ctx.fillStyle = "rgba(255, 107, 74, 0.16)";
      ctx.fillRect(rx, ry, rw, rh);
      ctx.strokeStyle = "#ff6b4a";
      ctx.lineWidth = lineW;
      ctx.strokeRect(rx, ry, rw, rh);
      ctx.restore();
    }

    if (b) {
      const radius = Math.max(14, Math.round(off.width / 54));
      const bx = Math.max(radius + 4, Math.min(off.width - radius - 4, b[0] * sx));
      const by = Math.max(radius + 4, Math.min(off.height - radius - 4, b[1] * sy));
      ctx.save();
      ctx.fillStyle = "#ff6b4a";
      ctx.beginPath();
      ctx.arc(bx, by, radius, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "#0d1117";
      ctx.font = "bold " + Math.max(12, Math.round(radius * 0.95)) + "px monospace";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText("#" + badgeNum, bx, by + 1);
      ctx.restore();
    }

    const dataUrl = off.toDataURL("image/png");
    const prefix = "data:image/png;base64,";
    if (typeof dataUrl === "string" && dataUrl.startsWith(prefix)) {
      return dataUrl.slice(prefix.length);
    }
    return null;
  } catch (_) {
    return null;
  }
}

function openAnnotPopover(selection) {
  const draftId = nextAnnotDraftId++;
  annotPending = Object.assign({ draftId }, selection);
  if (annotSubmittingDraftId === draftId) annotSubmittingDraftId = null;
  hoveredMirrorNode = null;
  const primary = annotPending.nodes && annotPending.nodes.length ? annotPending.nodes[0] : null;
  if (primary) {
    const extra = annotPending.nodes.length > 1 ? " (+" + (annotPending.nodes.length - 1) + " more)" : "";
    annotPopTarget.textContent = formatNodeSummary(primary) + extra;
  } else {
    annotPopTarget.textContent = annotPending.kind + " [" + annotPending.bounds.join(",") + "]";
  }
  annotComment.value = "";
  annotPopErr.textContent = "";
  annotPopErr.hidden = true;
  annotSubmit.disabled = false;
  if (annotSubmitNoShot) {
    annotSubmitNoShot.hidden = true;
    annotSubmitNoShot.disabled = false;
  }
  annotPopover.hidden = false;

  const box = displayRectToOverlay(annotPending.bounds);
  const wrapRect = screenWrap.getBoundingClientRect();
  const popW = Math.min(300, Math.max(200, (window.innerWidth || 320) - 16));
  const popH = 178;
  let left = 8;
  let top = 8;
  if (box) {
    left = Math.max(8 - wrapRect.left, Math.min((window.innerWidth || popW + 16) - wrapRect.left - popW - 8, box.left));
    if (box.top + box.height + popH + 12 <= (wrapRect.height || 400)) {
      top = box.top + box.height + 8;
    } else if (box.top - popH - 8 >= 8) {
      top = box.top - popH - 8;
    } else {
      top = Math.max(8, Math.min((wrapRect.height || popH + 16) - popH - 8, box.top + 8));
    }
  }
  if (box && wrapRect.left >= popW + 34) {
    left = -popW - 22;
    top = Math.max(0, Math.min(wrapRect.height - popH, box.top));
  }
  annotPopover.style.left = left.toFixed(0) + "px";
  annotPopover.style.top = top.toFixed(0) + "px";
  renderAnnotOverlay();
  annotComment.focus();
}

function closeAnnotPopover() {
  annotPending = null;
  annotSubmittingDraftId = null;
  if (annotPopover) annotPopover.hidden = true;
  if (annotPopErr) { annotPopErr.textContent = ""; annotPopErr.hidden = true; }
  if (annotSubmit) annotSubmit.disabled = false;
  if (annotSubmitNoShot) {
    annotSubmitNoShot.hidden = true;
    annotSubmitNoShot.disabled = false;
  }
  renderAnnotOverlay();
}

function showAnnotPanelNotice(msg) {
  if (!annotPanelMsg) return;
  if (!msg) {
    annotPanelMsg.textContent = "";
    annotPanelMsg.hidden = true;
  } else {
    annotPanelMsg.textContent = msg;
    annotPanelMsg.hidden = false;
  }
}

// For notices about the screen itself: visible whichever aside tab is selected.
function showAnnotScreenNotice(msg) {
  if (!annotScreenMsg) return;
  annotScreenMsg.textContent = msg || "";
  annotScreenMsg.hidden = !msg;
}

function isSameAnnotSession(sid, gen, guestGen) {
  return (
    annotGeneration === gen &&
    !sessionEnded &&
    !!current &&
    current.session_id === sid &&
    currentGuestGen === guestGen
  );
}

function isOutcomeUnknownResponse(resp, data) {
  return (
    resp.status === 504 ||
    !!(data && (data.outcome_unknown === true || data.code === "OUTCOME_UNKNOWN"))
  );
}

function annotationsApiPath(extra) {
  const sid = encodeURIComponent(current.session_id);
  const g = (typeof currentGuestGen === "number" && currentGuestGen > 0)
    ? ("g=" + encodeURIComponent(currentGuestGen))
    : "";
  const base = "/api/annotations/" + sid + (extra || "");
  if (!g) return auth(base);
  return auth(base + (base.includes("?") ? "&" : "?") + g);
}

function resetAnnotationsState() {
  annotGeneration += 1;
  annotMode = false;
  annotTool = "pick";
  annotItems = [];
  annotOpenCount = 0;
  annotDraft = null;
  hoveredMirrorNode = null;
  annotUnverifiedSeq = null;
  annotUnverifiedItems.clear();
  annotRemovedIds.clear();
  annotClearsPending = 0;
  showAnnotPanelNotice("");
  showAnnotScreenNotice("");
  closeAnnotPopover();
  renderAnnotationsPanel();
  renderAnnotOverlay();
}

function setAnnotMode(enabled) {
  const next = !!enabled && !!current && !sessionEnded && canAnnotateSession(current);
  if (next === annotMode) return;
  annotMode = next;
  if (annotMode) {
    cancelActivePointers();
    releaseHeldGuestKeys();
    pinchMode = false;
    scheduleTreeRefresh(50, true);
    fetchAnnotations();
  } else {
    annotDraft = null;
    hoveredMirrorNode = null;
    showAnnotScreenNotice("");
    closeAnnotPopover();
  }
  applyToolbarUi();
  renderAnnotOverlay();
}

function setAnnotTool(tool) {
  if (tool !== "pick" && tool !== "box" && tool !== "draw") return;
  annotTool = tool;
  if (tool !== "pick") hoveredMirrorNode = null;
  applyToolbarUi();
  renderAnnotOverlay();
}

function setAsideTab(tab, preserveNotice) {
  asideTab = tab === "annotations" ? "annotations" : "activity";
  const isAnnot = asideTab === "annotations";
  tabActivity.classList.toggle("active", !isAnnot);
  tabActivity.setAttribute("aria-selected", String(!isAnnot));
  tabAnnotations.classList.toggle("active", isAnnot);
  tabAnnotations.setAttribute("aria-selected", String(isAnnot));
  paneActivity.hidden = isAnnot;
  paneAnnotations.hidden = !isAnnot;
  if (isAnnot && current && !sessionEnded && canAnnotateSession(current)) {
    return fetchAnnotations(preserveNotice);
  }
  return null;
}

// Resolves true only when a list snapshot from this GET, or from a newer one,
// was applied to the panel.
function fetchAnnotations(preserveNotice) {
  if (!current || sessionEnded || !canAnnotateSession(current)) return Promise.resolve(false);
  const seq = ++annotListSeq;
  // A stalled GET must not hold back whoever is waiting on it: abort it, and it
  // settles with this newer one's result.
  if (annotListAbort) annotListAbort.abort();
  annotListAbort = new AbortController();
  annotListLatest = loadAnnotations(seq, preserveNotice, annotListAbort.signal);
  return annotListLatest;
}

async function loadAnnotations(seq, preserveNotice, signal) {
  const view = captureAnnotView();
  const revision = annotRevision;
  let list = null;
  try {
    const resp = await fetch(annotationsApiPath("?status=all"), { cache: "no-store", signal });
    if (!view.same()) return false;
    if (resp.status === 409) {
      markSessionEnded(view.sid);
      return false;
    }
    if (resp.ok) {
      const data = await resp.json();
      if (data && data.ok && Array.isArray(data.annotations)) list = data.annotations;
    }
  } catch (_) {}
  if (!view.same()) return false;
  if (seq !== annotListSeq) return annotListLatest;
  if (!list) return false;
  // A mutation reply landed while this GET was in flight, so it may predate it.
  if (revision !== annotRevision) return fetchAnnotations(preserveNotice);
  const listed = new Set(list.map((a) => a.id));
  for (const a of annotItems) {
    if (!listed.has(a.id)) annotRemovedIds.add(a.id);
  }
  annotItems = list;
  annotListApplied += 1;
  if (annotUnverifiedSeq !== null && annotClearsPending === 0 && seq > annotUnverifiedSeq) annotUnverifiedSeq = null;
  for (const [id, since] of annotUnverifiedItems) {
    if (seq > since) annotUnverifiedItems.delete(id);
  }
  if (!preserveNotice) showAnnotPanelNotice("");
  renderAnnotationsPanel();
  renderAnnotOverlay();
  return true;
}

function captureAnnotView() {
  const sid = current.session_id;
  const gen = annotGeneration;
  const guestGen = currentGuestGen;
  return { sid, same: () => isSameAnnotSession(sid, gen, guestGen) };
}

// Sends one mutation. `outcome` is "ok" (confirmed), "rejected" (the server
// answered with an error), "unknown" (it may have run: no reply, an unreadable
// success body, or OUTCOME_UNKNOWN) or "stale" (this view is gone).
async function sendAnnotationMutation(view, path, init) {
  let resp = null;
  let data = null;
  try {
    resp = await fetch(path, init);
    data = await resp.json();
  } catch (_) {}
  if (!view.same()) return { outcome: "stale" };
  if (resp && resp.status === 409) {
    markSessionEnded(view.sid);
    return { outcome: "stale" };
  }
  if (
    !resp ||
    isOutcomeUnknownResponse(resp, data) ||
    (resp.ok && !(data && typeof data.ok === "boolean"))
  ) {
    return { outcome: "unknown", resp, data };
  }
  return { outcome: resp.ok && data.ok ? "ok" : "rejected", resp, data };
}

async function reconcileUnknownMutation(view, summary) {
  showAnnotPanelNotice(summary + " Refreshing the list…");
  const refreshed = await fetchAnnotations(true);
  if (!view.same()) return;
  showAnnotPanelNotice(summary + " " + (refreshed ? "Refreshed list." : ANNOT_REFRESH_FAILED)
    + annotUnverifiedHint());
}

async function warnIfListStale(view, refresh) {
  if ((await refresh) || !view.same()) return;
  showAnnotPanelNotice("The change was saved, but the list could not be refreshed; it may be out of date."
    + annotUnverifiedHint());
}

// After a Clear, what is listed may be gone until a newer list GET says otherwise.
function markAnnotListUnverified() {
  annotUnverifiedSeq = annotListSeq;
  renderAnnotationsPanel();
}

function annotUnverifiedHint() {
  if (isAnnotListUnverified()) {
    return " Copy is disabled until the list refreshes; open the Annotations tab to retry.";
  }
  if (!annotUnverifiedItems.size) return "";
  const ids = Array.from(annotUnverifiedItems.keys(), (id) => "#" + id).join(", ");
  return " Copy excludes " + ids + " until the list refreshes; open the Annotations tab to retry.";
}

// No item can be trusted while a Clear is outstanding or not yet followed by a list.
function isAnnotListUnverified() {
  return annotUnverifiedSeq !== null || annotClearsPending > 0;
}

function isAnnotCopyable(id) {
  return !isAnnotListUnverified() && !annotUnverifiedItems.has(id);
}

function copyableAnnotations() {
  return annotItems.filter((a) => a.status === "open" && isAnnotCopyable(a.id));
}

// After an unconfirmed Resolve or Delete, until a newer list says what happened.
function markAnnotItemUnverified(id) {
  annotUnverifiedItems.set(id, annotListSeq);
  renderAnnotationsPanel();
}

// Idempotency key for one Add. It is reused until that Add is known to be
// stored, so a retry cannot store a second copy.
function newAnnotRequestId() {
  const bytes = new Uint8Array(16);
  if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return "view-" + Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

// Only the request id attributes a listed item to this draft's Add: another
// client can save the same kind, comment and bounds.
function findSavedAdd(requestId) {
  return annotItems.find((a) => a.request_id === requestId) || null;
}

function finishSavedDraft(draft, item, how) {
  const id = item.id;
  draft.requestId = null;
  draft.saveUnknown = false;
  showAnnotPanelNotice("Annotation #" + id + " was saved (" + how + "). It was not stored twice.");
  if (!annotPending || annotPending.draftId !== draft.draftId) return;
  if (String(annotComment.value || "").trim() === String(item.comment || "").trim()) {
    closeAnnotPopover();
    setAsideTab("annotations", true);
    return;
  }
  annotPopErr.textContent =
    "Your earlier text was saved as #" + id + ". Add saves the edited text as a new annotation.";
  annotPopErr.hidden = false;
  annotSubmit.disabled = false;
  if (annotSubmitNoShot) annotSubmitNoShot.disabled = false;
}

async function submitAnnotation(skipScreenshot) {
  if (!current || sessionEnded || !canAnnotateSession(current) || !annotPending) return;
  const draft = annotPending;
  const submittedDraftId = draft.draftId;
  if (annotSubmittingDraftId === submittedDraftId) return;
  const isSameDraft = () => !!(annotPending && annotPending.draftId === submittedDraftId);
  const enableSubmit = () => {
    annotSubmit.disabled = false;
    if (annotSubmitNoShot) annotSubmitNoShot.disabled = false;
  };

  const view = captureAnnotView();
  if (draft.saveUnknown) {
    // An earlier Add was never confirmed: look for it before sending again.
    annotSubmittingDraftId = submittedDraftId;
    annotSubmit.disabled = true;
    if (annotSubmitNoShot) annotSubmitNoShot.disabled = true;
    annotPopErr.textContent = "Checking whether the earlier attempt was saved…";
    annotPopErr.hidden = false;
    const refreshed = await fetchAnnotations(true);
    if (!view.same() || !isSameDraft()) return;
    annotSubmittingDraftId = null;
    if (!refreshed) {
      annotPopErr.textContent =
        "Save outcome unknown — nothing was resent. " + ANNOT_REFRESH_FAILED;
      enableSubmit();
      return;
    }
    const saved = findSavedAdd(draft.requestId);
    if (saved) {
      finishSavedDraft(draft, saved, "found in the refreshed list");
      return;
    }
  }

  // Read after the check above, so text edited while it ran is what gets sent.
  const comment = String(annotComment.value || "").trim();
  if (!comment) {
    annotPopErr.textContent = "Please enter a comment.";
    annotPopErr.hidden = false;
    enableSubmit();
    annotComment.focus();
    return;
  }

  const badgeNum = nextAnnotationNumber();
  let pngBase64 = null;
  if (!skipScreenshot) {
    pngBase64 = compositeAnnotationPng(draft, badgeNum);
    if (pngBase64 && decodedBase64ByteLength(pngBase64) > MAX_ANNOTATION_PNG_BYTES) {
      annotPopErr.textContent =
        "Annotated screenshot exceeds the 4 MiB limit. Click \"Save without screenshot\" to save without an image.";
      annotPopErr.hidden = false;
      if (annotSubmitNoShot) {
        annotSubmitNoShot.hidden = false;
        annotSubmitNoShot.disabled = false;
      }
      annotSubmit.disabled = false;
      return;
    }
  }

  annotSubmittingDraftId = submittedDraftId;
  annotSubmit.disabled = true;
  if (annotSubmitNoShot) annotSubmitNoShot.disabled = true;
  annotPopErr.hidden = true;

  const { w: dw, h: dh } = currentDisplaySize();
  if (!draft.requestId) draft.requestId = newAnnotRequestId();
  const requestId = draft.requestId;
  const payload = {
    action: "add",
    request_id: requestId,
    comment,
    kind: draft.kind,
    bounds: draft.bounds,
    nodes: draft.nodes || [],
    display: draft.display || { w: dw, h: dh },
  };
  if (draft.activity) payload.activity = draft.activity;
  if (draft.package) payload.package = draft.package;
  if (pngBase64) payload.image_png_base64 = pngBase64;
  const clearCountAtSend = annotClearCount;
  const clearPendingAtSend = annotClearsPending > 0;
  const listAppliedAtSend = annotListApplied;

  const { outcome, resp, data } = await sendAnnotationMutation(view, annotationsApiPath(""), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (outcome === "stale") return;
  if (outcome === "unknown") {
    draft.saveUnknown = true;
    const timedOut = !!resp && isOutcomeUnknownResponse(resp, data);
    const summary = "Annotation save " + (timedOut ? "timed out" : "was not confirmed")
      + " — it may have already succeeded.";
    showAnnotPanelNotice(summary + " Refreshing the list…");
    if (isSameDraft()) {
      annotPopErr.textContent = "Save outcome unknown — checking the list…";
      annotPopErr.hidden = false;
    }
    // Add stays disabled until the list answers.
    const refreshed = await fetchAnnotations(true);
    if (!view.same()) return;
    if (annotSubmittingDraftId === submittedDraftId) annotSubmittingDraftId = null;
    const saved = refreshed ? findSavedAdd(requestId) : null;
    if (saved) {
      finishSavedDraft(draft, saved, "found in the refreshed list");
      return;
    }
    const listState = refreshed
      ? "Refreshed list; this annotation is not shown yet."
      : ANNOT_REFRESH_FAILED;
    showAnnotPanelNotice(summary + " " + listState + annotUnverifiedHint());
    if (isSameDraft()) {
      annotPopErr.textContent =
        "Save outcome unknown — this annotation may have already been saved. " + listState
        + " Add checks the list again before resending.";
      annotPopErr.hidden = false;
      enableSubmit();
    }
    return;
  }
  if (annotSubmittingDraftId === submittedDraftId) annotSubmittingDraftId = null;
  if (outcome === "rejected") {
    if (isSameDraft()) {
      annotPopErr.textContent = (data && data.error) || ("Failed (HTTP " + resp.status + ")");
      annotPopErr.hidden = false;
      if (annotSubmitNoShot && (resp.status === 413 || String(annotPopErr.textContent).includes("image_png_base64"))) {
        annotSubmitNoShot.hidden = false;
        annotSubmitNoShot.disabled = false;
      }
      annotSubmit.disabled = false;
    }
    return;
  }
  annotRevision += 1;
  // The server may have processed an overlapping Clear after this Add.
  if (clearPendingAtSend || annotClearCount !== clearCountAtSend) markAnnotListUnverified();
  const added = data.annotation || null;
  if (data.removed || (added && annotRemovedIds.has(added.id))) {
    // The Add was stored and the item has been removed since.
    draft.requestId = null;
    draft.saveUnknown = false;
    const gone = (data.removed
      ? "Your earlier attempt was saved as #" + data.id
      : "Annotation #" + added.id + " was saved") + " and has since been removed.";
    showAnnotPanelNotice(gone);
    if (isSameDraft()) {
      annotPopErr.textContent = gone + " Add saves it again as a new annotation.";
      annotPopErr.hidden = false;
      enableSubmit();
    }
    await warnIfListStale(view, fetchAnnotations(true));
    return;
  }
  if (added && !annotItems.some((a) => a.id === added.id)) {
    annotItems.push(added);
    // A list applied while this Add was pending omits it: either that list is
    // older than the Add or the item is already gone. A newer list decides.
    if (annotListApplied !== listAppliedAtSend) annotUnverifiedItems.set(added.id, annotListSeq);
  }
  if (data.deduplicated && data.annotation) {
    renderAnnotationsPanel();
    renderAnnotOverlay();
    finishSavedDraft(draft, data.annotation, "by an earlier attempt");
    await warnIfListStale(view, fetchAnnotations(true));
    return;
  }
  showAnnotPanelNotice("");
  if (isSameDraft()) {
    if (String(annotComment.value || "").trim() === comment) {
      closeAnnotPopover();
    } else {
      // Edited while the Add was pending: keep the text, as a new annotation.
      draft.requestId = null;
      draft.saveUnknown = false;
      annotPopErr.textContent = "Your earlier text was saved"
        + (added ? " as #" + added.id : "") + ". Add saves the edited text as a new annotation.";
      annotPopErr.hidden = false;
      enableSubmit();
    }
  }
  const refresh = setAsideTab("annotations");
  renderAnnotationsPanel();
  renderAnnotOverlay();
  await warnIfListStale(view, refresh);
}

// Applies a confirmed mutation locally, then reloads the server's list: replies
// can arrive in a different order from the one the server processed them in.
async function applyConfirmedMutation(view, change) {
  annotRevision += 1;
  change();
  showAnnotPanelNotice("");
  renderAnnotationsPanel();
  renderAnnotOverlay();
  await warnIfListStale(view, fetchAnnotations());
}

async function resolveAnnotation(id) {
  if (!current || sessionEnded || !canAnnotateSession(current)) return;
  const view = captureAnnotView();
  const { outcome, data } = await sendAnnotationMutation(view, annotationsApiPath(""), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: "resolve", id }),
  });
  if (outcome === "unknown") {
    markAnnotItemUnverified(id);
    await reconcileUnknownMutation(view,
      "Resolve outcome unknown — annotation #" + id + " may already be resolved.");
  } else if (outcome === "ok") {
    await applyConfirmedMutation(view, () => {
      const idx = annotItems.findIndex((a) => a.id === id);
      if (idx >= 0 && data.annotation) annotItems[idx] = data.annotation;
    });
  }
}

async function deleteAnnotation(id) {
  if (!current || sessionEnded || !canAnnotateSession(current)) return;
  const view = captureAnnotView();
  const { outcome } = await sendAnnotationMutation(view,
    annotationsApiPath("/" + encodeURIComponent(id)), { method: "DELETE" });
  if (outcome === "unknown") {
    markAnnotItemUnverified(id);
    await reconcileUnknownMutation(view,
      "Delete outcome unknown — annotation #" + id + " may already be deleted.");
  } else if (outcome === "ok") {
    await applyConfirmedMutation(view, () => {
      annotRemovedIds.add(id);
      annotItems = annotItems.filter((a) => a.id !== id);
    });
  }
}

async function clearAnnotations() {
  if (!current || sessionEnded || !canAnnotateSession(current)) return;
  const view = captureAnnotView();
  // Only what was listed when Clear was sent is known to be gone; anything
  // added since may have been accepted after the Clear.
  const sentIds = new Set(annotItems.map((a) => a.id));
  const genAtSend = annotGeneration;
  annotClearCount += 1;
  annotClearsPending += 1;
  renderAnnotationsPanel();
  const { outcome } = await sendAnnotationMutation(view, annotationsApiPath(""), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: "clear", status: "all" }),
  });
  // A reset view has already dropped its count.
  if (annotGeneration === genAtSend) {
    annotClearsPending -= 1;
    renderAnnotationsPanel();
  }
  if (outcome === "unknown") {
    markAnnotListUnverified();
    await reconcileUnknownMutation(view,
      "Clear outcome unknown — annotations may already have been cleared.");
  } else if (outcome === "ok") {
    await applyConfirmedMutation(view, () => {
      for (const id of sentIds) annotRemovedIds.add(id);
      annotItems = annotItems.filter((a) => !sentIds.has(a.id));
      markAnnotListUnverified();
    });
  } else if (outcome === "rejected" && annotUnverifiedSeq !== null) {
    // Lists applied while this Clear was pending could not lift an earlier mark.
    await fetchAnnotations(true);
  }
}

function formatAnnotationBlock(item) {
  const lines = [];
  const act = item.activity || "unknown activity";
  const statusTag = item.status === "resolved" ? " (resolved)" : "";
  lines.push("### #" + item.id + " [" + (item.kind || "element") + "] — " + act + statusTag);
  const nodes = Array.isArray(item.nodes) ? item.nodes : [];
  if (nodes.length > 0) {
    lines.push("- **Element:** " + formatNodeSummary(nodes[0]));
    if (nodes.length > 1) {
      const extras = nodes.slice(1, 5).map((n) => formatNodeSummary(n)).join("; ");
      lines.push("- **Other intersecting views:** " + extras + (nodes.length > 5 ? " (+" + (nodes.length - 5) + " more)" : ""));
    }
  }
  // A box or sketch marks its own area, which differs from the views it touches.
  if (item.bounds && (!nodes.length || item.kind === "box" || item.kind === "draw")) {
    lines.push("- **Bounds:** `[" + item.bounds.join(",") + "]`");
  }
  lines.push("- **Comment:** " + item.comment);
  if (item.screenshot_path) {
    lines.push("- **Screenshot:** `" + item.screenshot_path + "`");
  }
  return lines.join("\n");
}

function formatAnnotationsForAgent(items) {
  const list = Array.isArray(items) ? items : [];
  if (!list.length) return "";
  const sid = current ? current.session_id : "session";
  const pkg = (current && current.package) || mirrorMeta.package || "";
  const header = "Please address the following Android UI annotation" + (list.length === 1 ? "" : "s")
    + " from Raydo session `" + sid + "`" + (pkg ? " (" + pkg + ")" : "") + ":";
  const blocks = list.map(formatAnnotationBlock);
  const footer = "Use `raydo_annotations` (`{\"action\": \"resolve\", \"id\": <id>}`) once each item is fixed.";
  return [header, "", blocks.join("\n\n"), "", footer].join("\n");
}

function renderAnnotationsPanel() {
  const openItems = annotItems.filter((a) => a.status === "open");
  annotOpenCount = openItems.length;
  if (tabAnnotations) {
    tabAnnotations.textContent = "Annotations (" + annotOpenCount + ")";
  }
  applyToolbarUi();
  const canAnnot = canAnnotateSession(current);
  if (btnAnnotCopyAll) btnAnnotCopyAll.disabled = !canAnnot || copyableAnnotations().length === 0;
  if (btnAnnotClear) btnAnnotClear.disabled = !canAnnot || annotItems.length === 0;
  if (!annotList || !annotEmpty) return;

  const visible = annotShowResolvedFlag ? annotItems : openItems;
  annotList.textContent = "";
  annotEmpty.hidden = visible.length > 0;
  if (!visible.length) {
    if (current && !canAnnot) {
      annotEmpty.textContent = "Annotations require an interactive raydo serve session.";
    } else {
      annotEmpty.textContent = annotItems.length > 0
        ? "All annotations are resolved. Toggle Resolved to review them."
        : "No open annotations yet. Click Annotate to pick a view, draw a box, or sketch on the screen.";
    }
    return;
  }

  for (const item of visible) {
    const li = el("li", "annot-item" + (item.status === "resolved" ? " resolved" : ""));
    const head = el("div", "annot-item-head");
    head.appendChild(el("span", "annot-num", "#" + item.id));
    head.appendChild(el("span", "annot-tag", item.kind || "element"));
    if (item.status === "resolved") {
      head.appendChild(el("span", "annot-tag ok", "resolved"));
    }
    const unverified = !isAnnotCopyable(item.id);
    if (unverified) {
      head.appendChild(el("span", "annot-tag", "unverified"));
    }
    const actName = item.activity ? shortClassName(item.activity) : "-";
    const actEl = el("span", "annot-act", actName);
    actEl.title = item.activity || "";
    head.appendChild(actEl);
    li.appendChild(head);

    const nodes = Array.isArray(item.nodes) ? item.nodes : [];
    const viewSummary = nodes.length > 0
      ? formatNodeSummary(nodes[0]) + (nodes.length > 1 ? " (+" + (nodes.length - 1) + " more)" : "")
      : (item.bounds ? "[" + item.bounds.join(",") + "]" : "");
    if (viewSummary) {
      li.appendChild(el("div", "annot-view", viewSummary));
    }

    li.appendChild(el("div", "annot-comment", item.comment));

    if (item.screenshot_path) {
      const shotEl = el("div", "annot-shot", "png: " + projectName(item.screenshot_path));
      shotEl.title = item.screenshot_path;
      li.appendChild(shotEl);
    }

    const actions = el("div", "annot-item-actions");
    const copyBtn = el("button", "btn small", "Copy");
    copyBtn.type = "button";
    copyBtn.disabled = unverified;
    copyBtn.addEventListener("click", () => {
      if (!isAnnotCopyable(item.id)) return;
      copyTextToClipboard(formatAnnotationsForAgent([item]), copyBtn, "Copy", "Copied!");
    });
    actions.appendChild(copyBtn);

    if (item.status === "open") {
      const resBtn = el("button", "btn small", "Resolve");
      resBtn.type = "button";
      resBtn.addEventListener("click", () => resolveAnnotation(item.id));
      actions.appendChild(resBtn);
    }

    const delBtn = el("button", "btn small danger", "Delete");
    delBtn.type = "button";
    delBtn.addEventListener("click", () => deleteAnnotation(item.id));
    actions.appendChild(delBtn);

    li.appendChild(actions);
    annotList.appendChild(li);
  }
}

function handleAnnotPointerDown(e, pt) {
  showAnnotScreenNotice("");
  if (annotPending) closeAnnotPopover();
  const { w: dw, h: dh } = currentDisplaySize();
  const act = currentActivityName();
  const pkg = mirrorMeta.package || (current && current.package) || "";

  if (annotTool === "pick") {
    const frameSnapshot = captureFrameSnapshot();
    const node = findDeepestNodeAt(pt);
    const bounds = node
      ? node.bounds
      : [
          Math.max(0, pt.x - 24),
          Math.max(0, pt.y - 24),
          Math.min(dw, pt.x + 24),
          Math.min(dh, pt.y + 24),
        ];
    openAnnotPopover({
      kind: "element",
      bounds,
      nodes: node ? [snapshotNode(node)] : [],
      activity: act,
      package: pkg,
      display: { w: dw, h: dh },
      frameSnapshot,
    });
    return;
  }

  try { screenWrap.setPointerCapture(e.pointerId); } catch (_) {}
  if (annotTool === "box") {
    annotDraft = {
      pointerId: e.pointerId,
      epoch: screenEpoch,
      tool: "box",
      startPt: pt,
      curPt: pt,
      bounds: [pt.x, pt.y, Math.min(dw, pt.x + 1), Math.min(dh, pt.y + 1)],
    };
  } else {
    annotDraft = {
      pointerId: e.pointerId,
      epoch: screenEpoch,
      tool: "draw",
      points: [pt],
      bounds: [pt.x, pt.y, Math.min(dw, pt.x + 1), Math.min(dh, pt.y + 1)],
    };
  }
  renderAnnotOverlay();
}

function handleAnnotPointerMove(e) {
  if (annotDraft && e.pointerId === annotDraft.pointerId) {
    const pt = clientToDisplay(e.clientX, e.clientY, true);
    if (!pt) return;
    if (annotDraft.tool === "box") {
      annotDraft.curPt = pt;
      annotDraft.bounds = [
        Math.min(annotDraft.startPt.x, pt.x),
        Math.min(annotDraft.startPt.y, pt.y),
        Math.max(annotDraft.startPt.x, pt.x),
        Math.max(annotDraft.startPt.y, pt.y),
      ];
    } else if (annotDraft.tool === "draw") {
      const last = annotDraft.points[annotDraft.points.length - 1];
      if (!last || Math.hypot(pt.x - last.x, pt.y - last.y) >= 3) {
        if (annotDraft.points.length < 512) annotDraft.points.push(pt);
      }
    }
    renderAnnotOverlay();
    return;
  }
  if (annotTool === "pick" && !annotPending) {
    const pt = clientToDisplay(e.clientX, e.clientY, false);
    const hit = pt ? findDeepestNodeAt(pt) : null;
    if (hit !== hoveredMirrorNode) {
      hoveredMirrorNode = hit;
      renderAnnotOverlay();
    }
  }
}

function finishAnnotPointer(e, cancelled) {
  if (!annotDraft || e.pointerId !== annotDraft.pointerId) return;
  const draft = annotDraft;
  annotDraft = null;
  try {
    if (screenWrap.hasPointerCapture && screenWrap.hasPointerCapture(e.pointerId)) {
      screenWrap.releasePointerCapture(e.pointerId);
    }
  } catch (_) {}
  if (cancelled) {
    renderAnnotOverlay();
    return;
  }
  if (draft.epoch !== screenEpoch || isRotationPending()) {
    // The drawn coordinates belong to a screen that is no longer shown.
    showAnnotScreenNotice("Screen changed during the gesture; it was discarded. Draw it again.");
    renderAnnotOverlay();
    return;
  }
  const frameSnapshot = captureFrameSnapshot();
  const { w: dw, h: dh } = currentDisplaySize();
  const act = currentActivityName();
  const pkg = mirrorMeta.package || (current && current.package) || "";

  if (draft.tool === "box") {
    const endPt = clientToDisplay(e.clientX, e.clientY, true) || draft.curPt;
    const l = Math.min(draft.startPt.x, endPt.x);
    const t = Math.min(draft.startPt.y, endPt.y);
    const r = Math.max(draft.startPt.x, endPt.x);
    const b = Math.max(draft.startPt.y, endPt.y);
    if ((r - l) < 8 && (b - t) < 8) {
      // Tiny drag: fall back to picking deepest element at click point
      const node = findDeepestNodeAt(endPt);
      const bounds = node
        ? node.bounds
        : [Math.max(0, l - 20), Math.max(0, t - 20), Math.min(dw, r + 20), Math.min(dh, b + 20)];
      openAnnotPopover({
        kind: "element",
        bounds,
        nodes: node ? [snapshotNode(node)] : [],
        activity: act,
        package: pkg,
        display: { w: dw, h: dh },
        frameSnapshot,
      });
      return;
    }
    const bounds = [l, t, r, b];
    openAnnotPopover({
      kind: "box",
      bounds,
      nodes: findNodesIntersecting(bounds),
      activity: act,
      package: pkg,
      display: { w: dw, h: dh },
      frameSnapshot,
    });
  } else if (draft.tool === "draw") {
    const pts = draft.points;
    let minX = dw, minY = dh, maxX = 0, maxY = 0;
    for (const p of pts) {
      if (p.x < minX) minX = p.x;
      if (p.y < minY) minY = p.y;
      if (p.x > maxX) maxX = p.x;
      if (p.y > maxY) maxY = p.y;
    }
    if (maxX - minX < 12) { minX = Math.max(0, minX - 12); maxX = Math.min(dw, maxX + 12); }
    if (maxY - minY < 12) { minY = Math.max(0, minY - 12); maxY = Math.min(dh, maxY + 12); }
    const bounds = [Math.round(minX), Math.round(minY), Math.round(maxX), Math.round(maxY)];
    openAnnotPopover({
      kind: "freehand",
      bounds,
      nodes: findNodesIntersecting(bounds),
      strokePts: pts,
      activity: act,
      package: pkg,
      display: { w: dw, h: dh },
      frameSnapshot,
    });
  }
}

screenWrap.addEventListener("pointerdown", (e) => {
  if (!current || sessionEnded) return;
  if (isInsideElement(e.target, annotPopover)) return;
  if (e.pointerType === "mouse" && e.button !== 0) return;
  const pt = clientToDisplay(e.clientX, e.clientY, false);
  if (!pt) return;
  e.preventDefault();
  if (annotMode) {
    handleAnnotPointerDown(e, pt);
    return;
  }
  screenWrap.focus({ preventScroll: true });
  if (current.watch_only) {
    applyToolbarUi();
    return;
  }
  if (!sendInput({ t: "touch", phase: "down", id: e.pointerId, x: pt.x, y: pt.y })) {
    return;
  }
  try { screenWrap.setPointerCapture(e.pointerId); } catch (_) {}

  const usePinch = (e.altKey || pinchMode) && activePointers.size === 0 && e.pointerType !== "touch";
  let mirrorId = null;
  let mirrorPt = null;
  if (usePinch) {
    const candId = syntheticMirrorId(e.pointerId);
    const candPt = mirrorDisplayPoint(pt);
    if (sendInput({ t: "touch", phase: "down", id: candId, x: candPt.x, y: candPt.y })) {
      mirrorId = candId;
      mirrorPt = candPt;
    }
  }

  const dotEl = el("div", "touch-dot");
  overlay.appendChild(dotEl);
  let trailEl = null;
  let mirrorDotEl = null;
  let pinchLineEl = null;
  let pivotEl = null;
  if (mirrorId !== null) {
    mirrorDotEl = el("div", "touch-dot mirror");
    overlay.appendChild(mirrorDotEl);
    pivotEl = el("div", "pinch-pivot");
    overlay.appendChild(pivotEl);
    pinchLineEl = svgEl("line", {
      stroke: "#4f9cf9",
      "stroke-width": "2",
      "stroke-dasharray": "5 4",
      "stroke-opacity": "0.85",
    });
    gestureSvg.appendChild(pinchLineEl);
  } else {
    trailEl = svgEl("polyline", {
      fill: "none",
      stroke: "#3fb950",
      "stroke-width": "3",
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
      "stroke-opacity": "0.8",
    });
    gestureSvg.appendChild(trailEl);
  }

  const entry = {
    x: pt.x,
    y: pt.y,
    startX: pt.x,
    startY: pt.y,
    mirrorId,
    mirrorPt,
    overlayPts: [],
    dotEl,
    mirrorDotEl,
    pivotEl,
    pinchLineEl,
    trailEl,
  };
  activePointers.set(e.pointerId, entry);
  updatePointerVisuals(entry);
});

screenWrap.addEventListener("pointermove", (e) => {
  if (annotMode) {
    handleAnnotPointerMove(e);
    return;
  }
  const entry = activePointers.get(e.pointerId);
  if (!entry) return;
  const pt = clientToDisplay(e.clientX, e.clientY, true);
  if (!pt) return;
  if (entry.x === pt.x && entry.y === pt.y) return;
  entry.x = pt.x;
  entry.y = pt.y;
  sendInput({ t: "touch", phase: "move", id: e.pointerId, x: pt.x, y: pt.y });
  if (entry.mirrorId !== null) {
    const mpt = mirrorDisplayPoint(pt);
    if (!entry.mirrorPt || entry.mirrorPt.x !== mpt.x || entry.mirrorPt.y !== mpt.y) {
      entry.mirrorPt = mpt;
      sendInput({ t: "touch", phase: "move", id: entry.mirrorId, x: mpt.x, y: mpt.y });
    }
  }
  updatePointerVisuals(entry);
});

screenWrap.addEventListener("pointerleave", () => {
  if (hoveredMirrorNode) {
    hoveredMirrorNode = null;
    renderAnnotOverlay();
  }
});

function finishPointer(e, phase) {
  if (annotDraft && e.pointerId === annotDraft.pointerId) {
    finishAnnotPointer(e, phase === "cancel");
    return;
  }
  if (annotMode) return;
  const entry = activePointers.get(e.pointerId);
  if (!entry) return;
  const pt = clientToDisplay(e.clientX, e.clientY, true) || { x: entry.x, y: entry.y };
  if (phase === "cancel") {
    for (const [pid, item] of activePointers.entries()) {
      clearPointerVisuals(item, false);
      try {
        if (screenWrap.hasPointerCapture && screenWrap.hasPointerCapture(pid)) {
          screenWrap.releasePointerCapture(pid);
        }
      } catch (_) {}
    }
    activePointers.clear();
    sendInput({ t: "touch", phase: "cancel", id: e.pointerId, x: pt.x, y: pt.y });
    return;
  }
  const dragged = Math.hypot(pt.x - entry.startX, pt.y - entry.startY) >= 24;
  activePointers.delete(e.pointerId);
  try {
    if (screenWrap.hasPointerCapture && screenWrap.hasPointerCapture(e.pointerId)) {
      screenWrap.releasePointerCapture(e.pointerId);
    }
  } catch (_) {}
  clearPointerVisuals(entry, dragged);
  if (entry.mirrorId !== null) {
    const mpt = mirrorDisplayPoint(pt);
    sendInput({ t: "touch", phase: "up", id: entry.mirrorId, x: mpt.x, y: mpt.y });
  }
  sendInput({ t: "touch", phase: "up", id: e.pointerId, x: pt.x, y: pt.y });
}

screenWrap.addEventListener("pointerup", (e) => finishPointer(e, "up"));
screenWrap.addEventListener("pointercancel", (e) => finishPointer(e, "cancel"));

screenWrap.addEventListener("wheel", (e) => {
  if (!current || sessionEnded || annotMode) return;
  if (isInsideElement(e.target, annotPopover)) return;
  if (!hasDecodedFrame() || isRotationPending() || activePointers.size > 0) return;
  const pt = clientToDisplay(e.clientX, e.clientY, false);
  if (!pt) return;
  e.preventDefault();
  if (current.watch_only) {
    applyToolbarUi();
    return;
  }
  const scale = e.deltaMode === 1 ? 40 : (e.deltaMode === 2 ? 400 : 1);
  if (e.ctrlKey) {
    const delta = Math.round(e.deltaY * scale);
    if (!delta) return;
    sendInput({ t: "pinch", x: pt.x, y: pt.y, delta });
    return;
  }
  sendInput({
    t: "scroll",
    x: pt.x,
    y: pt.y,
    dx: Math.round(e.deltaX * scale),
    dy: Math.round(e.deltaY * scale),
  });
}, { passive: false });

function isHostPickerActive() {
  if (document.querySelector("[data-t3code-annotation-ui]")) return true;
  return !!(document.documentElement && document.documentElement.classList &&
    document.documentElement.classList.contains("__paseo-select-mode"));
}

function isTextInputFocused() {
  let active = document.activeElement;
  while (active && active.shadowRoot && active.shadowRoot.activeElement) {
    active = active.shadowRoot.activeElement;
  }
  if (!active) return false;
  const tag = active.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  return !!active.isContentEditable;
}

function isShadowHostFocused(target) {
  const active = document.activeElement;
  if (active && active !== screenWrap && active.shadowRoot) return true;
  if (active && active.getRootNode && active !== document.body && active !== document.documentElement &&
      !detail.contains(active)) return true;
  if (target && target !== screenWrap && target.shadowRoot) return true;
  return false;
}

document.addEventListener("keydown", (e) => {
  if (e.defaultPrevented || isHostPickerActive()) return;
  if (!current || detail.hidden || sessionEnded) return;
  if (!helpPop.hidden && e.key === "Escape") {
    e.preventDefault();
    toggleHelp(false);
    btnHelp.focus();
    return;
  }
  if (!annotPopover.hidden) {
    if (e.key === "Escape") {
      e.preventDefault();
      closeAnnotPopover();
    }
    return;
  }
  if (current.watch_only) {
    if (annotMode && e.key === "Escape") {
      e.preventDefault();
      setAnnotMode(false);
    }
    return;
  }
  if (openUrlPop && !openUrlPop.hidden && e.key === "Escape") {
    e.preventDefault();
    hideOpenUrlPop();
    screenWrap.focus({ preventScroll: true });
    return;
  }
  const origin = (e.composedPath && e.composedPath()[0]) || e.target;
  if (isEditableElement(origin) || isEditableElement(e.target) || isTextInputFocused() || isShadowHostFocused(e.target)) return;
  if (annotMode) {
    if (e.key === "Escape") {
      e.preventDefault();
      setAnnotMode(false);
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey) {
    if (e.key && e.key.toLowerCase() === "a" && document.activeElement === screenWrap) {
      e.preventDefault();
      // Android META_CTRL_ON (0x1000) | META_CTRL_LEFT_ON (0x2000)
      sendInput({ t: "key", code: "KEYCODE_A", phase: "press", meta: 0x3000 });
    }
    return;
  }
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  if (document.activeElement && document.activeElement.tagName === "BUTTON" && (e.key === "Enter" || e.key === " ")) {
    return;
  }
  const kc = KEY_MAP[e.key];
  if (kc) {
    e.preventDefault();
    if (!e.repeat) {
      if (sendInput({ t: "key", code: kc, phase: "down" })) {
        heldGuestKeys.add(kc);
      }
    }
    return;
  }
  if (e.key && e.key.length === 1) {
    e.preventDefault();
    sendInput({ t: "text", s: e.key });
  }
});

document.addEventListener("keyup", (e) => {
  if (e.defaultPrevented || isHostPickerActive()) return;
  if (!current || detail.hidden) return;
  const origin = (e.composedPath && e.composedPath()[0]) || e.target;
  if (heldGuestKeys.size === 0 && (!annotPopover.hidden || annotMode || isEditableElement(origin) || isEditableElement(e.target) || isTextInputFocused() || isShadowHostFocused(e.target))) {
    return;
  }
  const kc = KEY_MAP[e.key];
  if (kc && heldGuestKeys.delete(kc)) {
    e.preventDefault();
    sendInput({ t: "key", code: kc, phase: "up" });
  }
});

document.addEventListener("paste", (e) => {
  if (e.defaultPrevented || isHostPickerActive()) return;
  if (!current || detail.hidden || current.watch_only || sessionEnded) return;
  const origin = (e.composedPath && e.composedPath()[0]) || e.target;
  if (!annotPopover.hidden || annotMode || isEditableElement(origin) || isEditableElement(e.target) || isTextInputFocused() || isShadowHostFocused(e.target)) {
    return;
  }
  const raw = (e.clipboardData && e.clipboardData.getData("text/plain")) || "";
  if (!raw) return;
  e.preventDefault();
  const normalized = raw.replace(/\r\n?/g, "\n");
  const asciiOnly = normalized.replace(/[^\x20-\x7e\n\t]/g, "");
  const dropped = normalized.length - asciiOnly.length;
  const MAX_PASTE_CHARS = 2048;
  const PASTE_CHUNK = 64;
  const truncated = asciiOnly.length > MAX_PASTE_CHARS;
  const toSend = asciiOnly.slice(0, MAX_PASTE_CHARS);
  if (!toSend) {
    addEvent({ source: "panel", cmd: "paste", status: "bad", note: "ASCII text only" }, "action");
    return;
  }
  for (let i = 0; i < toSend.length; i += PASTE_CHUNK) {
    sendInput({ t: "text", s: toSend.slice(i, i + PASTE_CHUNK) });
  }
  if (dropped > 0 || truncated) {
    const notes = [];
    if (dropped > 0) notes.push(dropped + " non-ASCII skipped");
    if (truncated) notes.push("capped at " + MAX_PASTE_CHARS + " chars");
    addEvent({ source: "panel", cmd: "paste", status: "ok", note: notes.join(", ") }, "action");
  }
});

function sendKeyPress(code) {
  sendInput({ t: "key", code, phase: "down" });
  sendInput({ t: "key", code, phase: "up" });
  screenWrap.focus({ preventScroll: true });
}

btnBack.addEventListener("click", () => sendKeyPress("KEYCODE_BACK"));
btnHome.addEventListener("click", () => {
  if (current && current.has_home === false) return;
  sendKeyPress("KEYCODE_HOME");
});
btnRecents.addEventListener("click", () => sendKeyPress("KEYCODE_APP_SWITCH"));
btnVolDown.addEventListener("click", () => sendKeyPress("KEYCODE_VOLUME_DOWN"));
btnVolUp.addEventListener("click", () => sendKeyPress("KEYCODE_VOLUME_UP"));
btnPower.addEventListener("click", () => sendKeyPress("KEYCODE_POWER"));
if (btnOpenUrl && openUrlPop && openUrlForm && openUrlInput) {
  btnOpenUrl.addEventListener("click", () => {
    if (!current || current.watch_only || sessionEnded) return;
    const willOpen = openUrlPop.hidden;
    if (willOpen) {
      openUrlPop.hidden = false;
      btnOpenUrl.setAttribute("aria-expanded", "true");
      if (openUrlStatus) {
        openUrlStatus.hidden = true;
        openUrlStatus.textContent = "";
        openUrlStatus.className = "url-status";
      }
      openUrlInput.focus();
      if (typeof openUrlInput.select === "function") openUrlInput.select();
    } else {
      hideOpenUrlPop();
      screenWrap.focus({ preventScroll: true });
    }
  });
  if (openUrlClose) {
    openUrlClose.addEventListener("click", () => {
      hideOpenUrlPop();
      screenWrap.focus({ preventScroll: true });
    });
  }
  openUrlForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!current || current.watch_only || sessionEnded) return;
    const urlValue = String(openUrlInput.value || "").trim();
    if (!urlValue) {
      if (openUrlStatus) {
        openUrlStatus.hidden = false;
        openUrlStatus.className = "url-status bad";
        openUrlStatus.textContent = "Enter a URL (e.g. myapp://item/42 or https://example.com/...).";
      }
      return;
    }
    const sid = current.session_id;
    const view = detailView;
    const gParam = (typeof currentGuestGen === "number" && currentGuestGen > 0)
      ? ("?g=" + encodeURIComponent(currentGuestGen))
      : "";
    if (openUrlGo) openUrlGo.disabled = true;
    if (openUrlStatus) {
      openUrlStatus.hidden = false;
      openUrlStatus.className = "url-status";
      openUrlStatus.textContent = "Opening URL…";
    }
    try {
      const resp = await fetch(auth("/api/open_url/" + encodeURIComponent(sid) + gParam), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ url: urlValue }),
      });
      let data = {};
      try { data = await resp.json(); } catch (_) {}
      if (!resp.ok || data.ok === false) {
        throw new Error(data.error || data.code || ("HTTP " + resp.status));
      }
      if (view !== detailView) return;
      const delivery = data.delivery ? (" · " + data.delivery) : "";
      const target = data.component || data.activity || "";
      addEvent({
        source: "panel",
        cmd: "open_url",
        status: "ok",
        text: urlValue,
        note: target + delivery,
        ts_ms: Date.now(),
      }, "action");
      if (openUrlStatus) {
        openUrlStatus.hidden = false;
        openUrlStatus.className = "url-status ok";
        openUrlStatus.textContent = "Opened" + (target ? " → " + target : "") + delivery;
      }
    } catch (err) {
      if (view !== detailView) return;
      const msg = (err && err.message) ? err.message : "Failed to open URL.";
      addEvent({
        source: "panel",
        cmd: "open_url",
        status: "bad",
        text: urlValue,
        note: msg,
        ts_ms: Date.now(),
      }, "action");
      if (openUrlStatus) {
        openUrlStatus.hidden = false;
        openUrlStatus.className = "url-status bad";
        openUrlStatus.textContent = msg;
      }
    } finally {
      if (openUrlGo && view === detailView) openUrlGo.disabled = false;
    }
  });
}
btnPinch.addEventListener("click", () => {
  if (!current || current.watch_only || sessionEnded) return;
  pinchMode = !pinchMode;
  applyToolbarUi();
  screenWrap.focus({ preventScroll: true });
});
btnShot.addEventListener("click", () => {
  if (!hasDecodedFrame()) return;
  const sid = current ? String(current.session_id).replace(/[^a-zA-Z0-9._-]+/g, "_") : "screen";
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const filename = "raydo-" + sid + "-" + stamp + ".png";
  frame.toBlob((blob) => {
    if (!blob) return;
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }, "image/png");
  screenWrap.focus({ preventScroll: true });
});
btnRotate.addEventListener("click", () => {
  if (!current || current.watch_only || sessionEnded || isRotationPending()) return;
  cancelActivePointers();
  const next = (currentRotation + 1) % 4;
  const preSeq = lastFrameGeneration;
  if (sendInput({ t: "rotate", rotation: next })) {
    pendingRotate = {
      minSeq: preSeq + 1,
      expectedW: 0,
      expectedH: 0,
      awaitingReply: true,
    };
    applyToolbarUi();
  }
  screenWrap.focus({ preventScroll: true });
});

btnAnnotate.addEventListener("click", () => {
  setAnnotMode(!annotMode);
});
btnAnnotPick.addEventListener("click", () => setAnnotTool("pick"));
btnAnnotBox.addEventListener("click", () => setAnnotTool("box"));
btnAnnotDraw.addEventListener("click", () => setAnnotTool("draw"));
btnAnnotCopy.addEventListener("click", () => {
  const openItems = copyableAnnotations();
  if (!openItems.length) return;
  copyTextToClipboard(formatAnnotationsForAgent(openItems), btnAnnotCopy, "Copy for Agent", "Copied!");
});
annotSubmit.addEventListener("click", () => submitAnnotation(false));
if (annotSubmitNoShot) {
  annotSubmitNoShot.addEventListener("click", () => submitAnnotation(true));
}
annotCancel.addEventListener("click", () => closeAnnotPopover());
annotComment.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    submitAnnotation(false);
  } else if (e.key === "Escape") {
    e.preventDefault();
    closeAnnotPopover();
  }
});
tabActivity.addEventListener("click", () => setAsideTab("activity"));
tabAnnotations.addEventListener("click", () => setAsideTab("annotations"));
btnAnnotCopyAll.addEventListener("click", () => {
  const openItems = copyableAnnotations();
  if (!openItems.length) return;
  copyTextToClipboard(formatAnnotationsForAgent(openItems), btnAnnotCopyAll, "Copy All for Agent", "Copied!");
});
btnAnnotClear.addEventListener("click", () => clearAnnotations());
annotShowResolved.addEventListener("change", () => {
  annotShowResolvedFlag = !!annotShowResolved.checked;
  renderAnnotationsPanel();
});

btnHelp.addEventListener("click", () => toggleHelp(helpPop.hidden));
if (btnPanel) {
  btnPanel.addEventListener("click", () => setPanelOpen(!panelOpen, true));
}
panelOpen = readPanelOpen();
applyPanelUi();
document.addEventListener("pointerdown", (e) => {
  if (!helpPop.hidden && !isInsideElement(e.target, helpPop) && !isInsideElement(e.target, btnHelp)) toggleHelp(false);
});
let theme = readTheme();
applyTheme(theme);
for (const btn of themeButtons) {
  btn.addEventListener("click", () => {
    theme = { system: "light", light: "dark", dark: "system" }[theme];
    try { localStorage.setItem("raydo-view-theme", theme); } catch (_) {}
    applyTheme(theme);
  });
}

window.addEventListener("resize", () => {
  if (current && !detail.hidden) positionMirrorDom();
});
if (typeof ResizeObserver === "function" && screenWrap) {
  try {
    const ro = new ResizeObserver(() => {
      if (current && !detail.hidden) positionMirrorDom();
    });
    ro.observe(screenWrap);
  } catch (_) {}
}

$("back").addEventListener("click", closeSession);
window.addEventListener("blur", () => {
  releaseHeldGuestKeys();
  cancelActivePointers();
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    releaseHeldGuestKeys();
    cancelActivePointers();
  }
});
window.addEventListener("pagehide", () => {
  cancelMirrorFetch();
  closeWs();
  stopFrameStream();
  if (source) { source.close(); source = null; }
});
window.addEventListener("pageshow", (e) => {
  if (e.persisted && current && !sessionEnded && current.stream) {
    connectEvents(current);
    startFrameStream(current.session_id);
    if (canReadTree(current)) {
      scheduleTreeRefresh(200);
    }
    if (canAnnotateSession(current)) {
      fetchAnnotations();
    }
  }
});
let addressHashPoll = null;
let addressHashPollTimeout = null;
function stopAddressHashPoll() {
  if (addressHashPoll !== null) {
    clearInterval(addressHashPoll);
    addressHashPoll = null;
  }
  if (addressHashPollTimeout !== null) {
    clearTimeout(addressHashPollTimeout);
    addressHashPollTimeout = null;
  }
}
function followAddressHash() {
  stopAddressHashPoll();
  if (!location.hash.startsWith("#s=")) {
    if (current) closeSession();
    return;
  }
  let wanted = "";
  try { wanted = decodeURIComponent(location.hash.slice(3)); } catch (error) { wanted = ""; }
  if (!wanted) {
    if (current) closeSession();
    return;
  }
  if (current && current.session_id === wanted && !detail.hidden) return;
  const openIfListed = () => {
    const found = sessions.find((s) => s.session_id === wanted);
    if (!found) return false;
    stopAddressHashPoll();
    openSession(found);
    return true;
  };
  if (openIfListed()) return;
  addressHashPoll = setInterval(openIfListed, 250);
  addressHashPollTimeout = setTimeout(stopAddressHashPoll, 5000);
}
window.addEventListener("hashchange", followAddressHash);
refresh();
followAddressHash();
</script>
</body>
</html>
"####;

#[cfg(test)]
mod tests {
    use super::PAGE;
    use std::io::Write;
    use std::process::{Command, Output, Stdio};

    fn extract_script() -> &'static str {
        let start_tag = "<script>";
        let end_tag = "</script>";
        let start = PAGE.find(start_tag).expect("PAGE should contain <script>") + start_tag.len();
        let end = PAGE[start..]
            .find(end_tag)
            .map(|i| start + i)
            .expect("PAGE should contain </script>");
        &PAGE[start..end]
    }

    fn run_page_js_scenario(test_body: &str) {
        let Some(output) = page_js_scenario_output(test_body) else {
            return;
        };
        assert!(
            output.status.success(),
            "node JS test failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    /// `None` when `node` is not installed.
    fn page_js_scenario_output(test_body: &str) -> Option<Output> {
        let page_js = serde_json::to_string(extract_script()).expect("serialize page script");
        let runner = format!(
            r#"
const assert = require("node:assert/strict");
const vm = require("node:vm");

const pageJs = {page_js};

async function flushMicrotasks(n = 16) {{
  for (let i = 0; i < n; i++) {{
    await Promise.resolve();
  }}
}}

function createHarness(opts = {{}}) {{
  let nowMs = 1000000;
  let nextTimerId = 1;
  const timers = new Map();

  class FakeDate extends Date {{
    constructor(...args) {{
      if (args.length === 0) super(nowMs);
      else super(...args);
    }}
    static now() {{ return nowMs; }}
  }}

  function fakeSetTimeout(fn, delay = 0, ...args) {{
    const id = nextTimerId++;
    timers.set(id, {{ id, fn, args, at: nowMs + Math.max(0, Number(delay) || 0), interval: null }});
    return id;
  }}
  function fakeClearTimeout(id) {{
    timers.delete(id);
  }}
  function fakeSetInterval(fn, delay = 0, ...args) {{
    const id = nextTimerId++;
    const step = Math.max(1, Number(delay) || 1);
    timers.set(id, {{ id, fn, args, at: nowMs + step, interval: step }});
    return id;
  }}
  function fakeClearInterval(id) {{
    timers.delete(id);
  }}
  function advanceTimers(ms) {{
    const target = nowMs + ms;
    while (true) {{
      let next = null;
      for (const t of timers.values()) {{
        if (t.at <= target && (!next || t.at < next.at || (t.at === next.at && t.id < next.id))) {{
          next = t;
        }}
      }}
      if (!next) break;
      nowMs = next.at;
      if (next.interval !== null) {{
        next.at = nowMs + next.interval;
      }} else {{
        timers.delete(next.id);
      }}
      if (typeof next.fn === "function") {{
        next.fn(...next.args);
      }}
    }}
    nowMs = target;
  }}

  class ClassList {{
    constructor() {{ this.set = new Set(); }}
    add(...names) {{ for (const n of names) this.set.add(n); }}
    remove(...names) {{ for (const n of names) this.set.delete(n); }}
    toggle(name, force) {{
      if (force === undefined) {{
        if (this.set.has(name)) {{ this.set.delete(name); return false; }}
        this.set.add(name); return true;
      }}
      if (force) this.set.add(name); else this.set.delete(name);
      return !!force;
    }}
    contains(name) {{ return this.set.has(name); }}
  }}

  let canvasToDataUrlHook = opts.canvasToDataUrl || null;
  let canvasDrawImageHook = opts.canvasDrawImage || null;

  class StubElement {{
    constructor(tagName, id = "") {{
      this.tagName = String(tagName || "div").toUpperCase();
      this.id = id;
      this.className = "";
      this.classList = new ClassList();
      this._textContent = "";
      this.hidden = false;
      this.disabled = false;
      this.title = "";
      this.type = "";
      this.value = "";
      this.width = 0;
      this.height = 0;
      this.tabIndex = 0;
      this.children = [];
      this.parentNode = null;
      this.listeners = new Map();
      this.attrs = new Map();
      this.style = {{ setProperty() {{}} }};
      this._drawOps = [];
      this._snapTag = null;
    }}
    get textContent() {{ return this._textContent; }}
    set textContent(v) {{
      this._textContent = String(v ?? "");
      if (this._textContent === "") {{
        for (const c of this.children) c.parentNode = null;
        this.children = [];
      }}
    }}
    get lastChild() {{
      return this.children.length ? this.children[this.children.length - 1] : null;
    }}
    appendChild(child) {{
      if (child.parentNode) child.remove();
      child.parentNode = this;
      this.children.push(child);
      return child;
    }}
    insertBefore(child, ref) {{
      if (child.parentNode) child.remove();
      child.parentNode = this;
      const idx = ref ? this.children.indexOf(ref) : -1;
      if (idx >= 0) this.children.splice(idx, 0, child);
      else this.children.push(child);
      return child;
    }}
    get isConnected() {{
      return this.parentNode !== null;
    }}
    prepend(child) {{
      if (child.parentNode) child.remove();
      child.parentNode = this;
      this.children.unshift(child);
      return child;
    }}
    remove() {{
      if (!this.parentNode) return;
      const idx = this.parentNode.children.indexOf(this);
      if (idx >= 0) this.parentNode.children.splice(idx, 1);
      this.parentNode = null;
    }}
    contains(node) {{
      let cur = node;
      while (cur) {{
        if (cur === this) return true;
        cur = cur.parentNode;
      }}
      return false;
    }}
    addEventListener(type, fn) {{
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }}
    dispatchEvent(ev) {{
      const list = this.listeners.get(ev.type) || [];
      for (const fn of list) fn(ev);
    }}
    click() {{
      this.dispatchEvent({{ type: "click", preventDefault() {{}} }});
    }}
    setAttribute(k, v) {{ this.attrs.set(k, String(v)); }}
    getAttribute(k) {{ return this.attrs.has(k) ? this.attrs.get(k) : null; }}
    hasAttribute(k) {{ return this.attrs.has(k); }}
    removeAttribute(k) {{ this.attrs.delete(k); }}
    getContext() {{
      const el = this;
      return {{
        clearRect() {{}},
        drawImage(src, ...rest) {{
          el._drawOps.push({{ src, args: rest, srcTag: src && src._snapTag }});
          if (src && src._snapTag) el._snapTag = src._snapTag;
          if (canvasDrawImageHook) canvasDrawImageHook(el, src, rest);
        }},
        strokeRect() {{}},
        fillRect() {{}},
        beginPath() {{}},
        moveTo() {{}},
        lineTo() {{}},
        stroke() {{}},
        arc() {{}},
        fill() {{}},
        fillText() {{}},
        save() {{}},
        restore() {{}},
      }};
    }}
    toDataURL(mime) {{
      if (canvasToDataUrlHook) return canvasToDataUrlHook(this, mime);
      const tag = this._snapTag || "default";
      return "data:image/png;base64," + Buffer.from("png:" + tag).toString("base64");
    }}
    focus() {{}}
    select() {{}}
    getBoundingClientRect() {{ return {{ left: 0, top: 0, width: 100, height: 200, right: 100, bottom: 200 }}; }}
    querySelector() {{ return null; }}
    hasPointerCapture() {{ return false; }}
    releasePointerCapture() {{}}
    setPointerCapture() {{}}
    toBlob(cb) {{ cb(null); }}
  }}

  const elementsById = new Map();
  const docListeners = new Map();
  const winListeners = new Map();
  const bodyEl = new StubElement("body");
  const docEl = new StubElement("html");
  const documentStub = {{
    readyState: "complete",
    hidden: false,
    activeElement: null,
    body: bodyEl,
    documentElement: docEl,
    getElementById(id) {{
      if (!elementsById.has(id)) elementsById.set(id, new StubElement("div", id));
      return elementsById.get(id);
    }},
    querySelector() {{ return null; }},
    createElement(tag) {{ return new StubElement(tag); }},
    createElementNS(_ns, tag) {{ return new StubElement(tag); }},
    addEventListener(type, fn) {{
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    }},
    execCommand() {{ return false; }},
  }};

  const createdSockets = [];
  class MockWebSocket {{
    constructor(url) {{
      this.url = url;
      this.readyState = MockWebSocket.OPEN;
      this.sent = [];
      this.closed = false;
      this.onopen = null;
      this.onmessage = null;
      this.onclose = null;
      this.onerror = null;
      createdSockets.push(this);
    }}
    send(data) {{ this.sent.push(data); }}
    close() {{
      if (this.readyState === MockWebSocket.CLOSED) return;
      this.readyState = MockWebSocket.CLOSED;
      this.closed = true;
      const sock = this;
      fakeSetTimeout(() => {{ if (sock.onclose) sock.onclose(); }}, 0);
    }}
    emitMessage(obj) {{
      if (this.onmessage) this.onmessage({{ data: JSON.stringify(obj) }});
    }}
  }}
  MockWebSocket.CONNECTING = 0;
  MockWebSocket.OPEN = 1;
  MockWebSocket.CLOSING = 2;
  MockWebSocket.CLOSED = 3;

  const createdEventSources = [];
  class MockEventSource {{
    constructor(url) {{
      this.url = url;
      this.closed = false;
      this.listeners = new Map();
      createdEventSources.push(this);
    }}
    addEventListener(type, fn) {{
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }}
    emit(type, data) {{
      const list = this.listeners.get(type) || [];
      for (const fn of list) fn({{ data: typeof data === "string" ? data : JSON.stringify(data) }});
    }}
    close() {{ this.closed = true; }}
  }}

  const windowStub = {{
    addEventListener(type, fn) {{
      if (!winListeners.has(type)) winListeners.set(type, []);
      winListeners.get(type).push(fn);
    }},
  }};

  let fetchHandler = opts.fetch || (async () => ({{ ok: true, status: 200, json: async () => ({{ sessions: [] }}) }}));

  const storageMap = new Map(Object.entries(opts.storage || {{}}));
  const localStorageStub = opts.localStorage || {{
    getItem(k) {{ return storageMap.has(k) ? storageMap.get(k) : null; }},
    setItem(k, v) {{ storageMap.set(String(k), String(v)); }},
    removeItem(k) {{ storageMap.delete(String(k)); }},
  }};

  const sandbox = {{
    console,
    Date: FakeDate,
    URLSearchParams,
    AbortController,
    TextDecoder,
    Blob,
    URL,
    WebSocket: MockWebSocket,
    EventSource: MockEventSource,
    document: documentStub,
    window: windowStub,
    localStorage: localStorageStub,
    navigator: {{}},
    location: {{
      search: "?t=test-token",
      protocol: "http:",
      host: "127.0.0.1:8080",
      pathname: "/",
      hash: "",
    }},
    history: {{ replaceState() {{}} }},
    fetch: (url, init) => fetchHandler(url, init),
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    setInterval: fakeSetInterval,
    clearInterval: fakeClearInterval,
    requestAnimationFrame: (fn) => fakeSetTimeout(fn, 16),
  }};
  sandbox.globalThis = sandbox;

  const ctx = vm.createContext(sandbox);
  vm.runInContext(pageJs, ctx);

  function dispatchWindow(type, ev = {{}}) {{
    const list = winListeners.get(type) || [];
    for (const fn of list) fn(Object.assign({{ type }}, ev));
  }}
  function dispatchDocument(type, ev = {{}}) {{
    const list = docListeners.get(type) || [];
    for (const fn of list) fn(Object.assign({{ type, preventDefault() {{ this.defaultPrevented = true; }} }}, ev));
  }}

  return {{
    ctx,
    eval: (code) => vm.runInContext(code, ctx),
    advanceTimers,
    now: () => nowMs,
    createdSockets,
    createdEventSources,
    dispatchWindow,
    dispatchDocument,
    storageMap,
    setFetch: (fn) => {{ fetchHandler = fn; }},
    setCanvasToDataUrl: (fn) => {{ canvasToDataUrlHook = fn; }},
    setCanvasDrawImage: (fn) => {{ canvasDrawImageHook = fn; }},
    getEl: (id) => documentStub.getElementById(id),
    capTray: documentStub.getElementById("cap-tray"),
  }};
}}

// A scenario parked on a promise that never settles leaves Node nothing to wait
// for, so it would otherwise exit 0.
let scenarioCompleted = false;
process.on("exit", (code) => {{
  if (code === 0 && !scenarioCompleted) {{
    console.error("page.rs JS scenario never completed");
    process.exitCode = 1;
  }}
}});

(async () => {{
{test_body}
}})().then(() => {{
  scenarioCompleted = true;
}}).catch((err) => {{
  console.error(err);
  process.exit(1);
}});
"#,
            page_js = page_js,
            test_body = test_body,
        );

        let mut child = match Command::new("node")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                raydo_test_support::require_prereq(
                    false,
                    "page.rs JS test",
                    "`node` not found on PATH (install Node.js to run the live-view page JS tests)",
                );
                return None;
            }
            Err(err) => panic!("failed to spawn `node` for page.rs JS test: {err}"),
        };

        child
            .stdin
            .as_mut()
            .expect("stdin pipe")
            .write_all(runner.as_bytes())
            .expect("write runner script to node stdin");

        Some(child.wait_with_output().expect("wait for node"))
    }

    #[test]
    fn a_scenario_that_never_completes_fails() {
        let Some(output) = page_js_scenario_output("await new Promise(() => {});") else {
            return;
        };
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("never completed"));
    }

    #[test]
    fn queue_full_disconnect_fails_pending_capabilities_and_reenables_buttons() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({ session_id: "sess-1", guest_gen: 1, stream: false, watch_only: false });
  showCapabilityPrompt({
    seq: 7,
    title: "Location",
    options: [{ kind: "hot_attach", id: "opt-loc", label: "Enable location" }],
  });
`);
const rec = h.eval(`capabilityCards.get(7)`);
assert.equal(rec.buttons.length, 1);
rec.buttons[0].click();

assert.equal(h.eval(`pendingCapabilities.has(7)`), true);
assert.equal(rec.buttons[0].disabled, true);
assert.equal(rec.statusEl.textContent, "Enabling…");
assert.equal(h.createdSockets.length, 1);
const sock = h.createdSockets[0];
assert.equal(h.eval(`ws !== null`), true);

sock.emitMessage({ ok: false, code: "QUEUE_FULL", disconnected: true });
h.advanceTimers(10);

assert.equal(sock.closed, true);
assert.equal(h.eval(`ws`), null);
assert.equal(h.eval(`pendingCapabilities.size`), 0);
assert.equal(rec.buttons[0].disabled, false);
assert.equal(rec.statusEl.hidden, false);
assert.equal(rec.statusEl.className, "cap-status bad");
assert.match(rec.statusEl.textContent, /Connection lost: the result is uncertain/);
"#,
        );
    }

    #[test]
    fn pagehide_fails_pending_capabilities_so_bfcache_restore_does_not_stick_disabled() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({ session_id: "sess-2", guest_gen: 2, stream: true, watch_only: false });
  showCapabilityPrompt({
    seq: 3,
    title: "Camera",
    options: [{ kind: "hot_attach", id: "opt-cam", label: "Enable camera" }],
  });
`);
const rec = h.eval(`capabilityCards.get(3)`);
rec.buttons[0].click();

assert.equal(h.eval(`pendingCapabilities.has(3)`), true);
assert.equal(rec.buttons[0].disabled, true);
assert.equal(h.createdSockets.length, 1);
const sock = h.createdSockets[0];

h.dispatchWindow("pagehide", { persisted: true });
h.advanceTimers(10);
h.dispatchWindow("pageshow", { persisted: true });

assert.equal(sock.closed, true);
assert.equal(h.eval(`ws`), null);
assert.equal(h.eval(`pendingCapabilities.size`), 0);
assert.equal(rec.buttons[0].disabled, false);
assert.equal(rec.statusEl.hidden, false);
assert.equal(rec.statusEl.className, "cap-status bad");
assert.match(rec.statusEl.textContent, /Connection lost: the result is uncertain/);
"#,
        );
    }

    #[test]
    fn stale_success_dismiss_timer_does_not_dismiss_replacement_card_across_sessions() {
        run_page_js_scenario(
            r#"
const h = createHarness();
// Part 1: switch from session A to session B with same seq=1 before 750ms elapses.
h.eval(`
  openSession({ session_id: "sess-a", guest_gen: 1, stream: false, watch_only: false });
  showCapabilityPrompt({
    seq: 1,
    title: "Prompt A",
    options: [{ kind: "hot_attach", id: "opt-a", label: "Enable A" }],
  });
`);
const recA = h.eval(`capabilityCards.get(1)`);
recA.buttons[0].click();
h.eval(`handleCapabilityReply({ prompt_seq: 1, ok: true });`);
assert.equal(recA.statusEl.textContent, "Enabled.");

h.advanceTimers(200);
h.eval(`
  openSession({ session_id: "sess-b", guest_gen: 1, stream: false, watch_only: false });
  showCapabilityPrompt({
    seq: 1,
    title: "Prompt B",
    options: [{ kind: "hot_attach", id: "opt-b", label: "Enable B" }],
  });
`);
const recB = h.eval(`capabilityCards.get(1)`);
assert.notEqual(recB, recA);
assert.equal(h.capTray.children.includes(recB.card), true);

h.advanceTimers(600);
assert.equal(h.eval(`capabilityCards.get(1)`) === recB, true);
assert.equal(h.capTray.children.includes(recB.card), true);

// Part 2: without switching sessions, the 750ms timer still dismisses the original card.
h.eval(`
  openSession({ session_id: "sess-c", guest_gen: 1, stream: false, watch_only: false });
  showCapabilityPrompt({
    seq: 1,
    title: "Prompt C",
    options: [{ kind: "hot_attach", id: "opt-c", label: "Enable C" }],
  });
`);
const recC = h.eval(`capabilityCards.get(1)`);
h.eval(`handleCapabilityReply({ prompt_seq: 1, ok: true });`);
h.advanceTimers(749);
assert.equal(h.eval(`capabilityCards.get(1)`) === recC, true);
assert.equal(h.capTray.children.includes(recC.card), true);

h.advanceTimers(1);
assert.equal(h.eval(`capabilityCards.has(1)`), false);
assert.equal(h.capTray.children.includes(recC.card), false);
"#,
        );
    }

    #[test]
    fn open_url_popover_submits_and_guards_keyboard_input() {
        run_page_js_scenario(
            r#"
const h = createHarness();
const fetchCalls = [];
h.ctx.fetch = async (url, init = {}) => {
  fetchCalls.push({ url, init });
  if (String(url).includes("/api/open_url/")) {
    return {
      ok: true,
      status: 200,
      json: async () => ({
        ok: true,
        component: "com.example.app/.DetailActivity",
        delivery: "on_new_intent",
      }),
    };
  }
  return { ok: true, status: 200, json: async () => ({ sessions: [] }) };
};

h.eval(`
  openSession({ session_id: "sess-url", guest_gen: 3, stream: false, watch_only: false });
  openUrlPop.hidden = true;
  openUrlInput.tagName = "INPUT";
`);

h.eval(`btnOpenUrl.click();`);
assert.equal(h.eval(`openUrlPop.hidden`), false);

// Typing while #open-url-input is focused must not send text to the guest WS.
h.eval(`
  document.activeElement = openUrlInput;
  for (const fn of (document.addEventListener ? [] : [])) {}
`);
// Trigger document keydown/paste directly via a small dispatch check:
assert.equal(h.eval(`isTextInputFocused()`), true);

h.eval(`
  openUrlInput.value = "myapp://item/42";
  openUrlForm.dispatchEvent({ type: "submit", preventDefault() {} });
`);

setImmediate(() => {
  const openCalls = fetchCalls.filter((c) => String(c.url).includes("/api/open_url/"));
  assert.equal(openCalls.length, 1);
  assert.equal(openCalls[0].url, "/api/open_url/sess-url?g=3&t=test-token");
  assert.equal(openCalls[0].init.method, "POST");
  assert.deepEqual(JSON.parse(openCalls[0].init.body), { url: "myapp://item/42" });
  assert.match(h.eval(`openUrlStatus.textContent`), /Opened → com\.example\.app\/\.DetailActivity/);
});
"#,
        );
    }

    #[test]
    fn picker_prompt_handles_cancel_and_oversize_client_guard() {
        run_page_js_scenario(
            r#"
const h = createHarness();
const fetchCalls = [];
h.ctx.fetch = async (url, init = {}) => {
  fetchCalls.push({ url, init });
  if (String(url).includes("/api/picker/")) {
    return { ok: true, status: 200, json: async () => ({ ok: true }) };
  }
  return { ok: true, status: 200, json: async () => ({ sessions: [] }) };
};

h.eval(`
  openSession({ session_id: "sess-pk", guest_gen: 5, stream: false, watch_only: false });
  showCapabilityPrompt({
    seq: 11,
    trigger: "intent_captured",
    title: "App requested a file",
    options: [
      { kind: "file_picker", id: "pick", label: "Choose file…", capture_seq: 9, accept: "image/*" },
      { kind: "cancel_picker", id: "cancel", label: "Cancel", capture_seq: 9 },
    ],
  });
`);

const rec = h.eval(`capabilityCards.get(11)`);
assert.equal(rec.buttons.length, 2);

// Oversized file is rejected client-side without touching fetch.
const fileInput = rec.card.children.find((c) => c.tagName === "INPUT");
assert.ok(fileInput, "hidden file input should be attached to picker card");
fileInput.files = [{ name: "huge.bin", size: 26 * 1024 * 1024, type: "application/octet-stream" }];
fileInput.dispatchEvent({ type: "change" });
assert.match(rec.statusEl.textContent, /25 MiB/);
assert.equal(fetchCalls.filter((c) => String(c.url).includes("/api/picker/")).length, 0);

// Clicking cancel posts {"cancel":true,"capture_seq":9} to /api/picker/sess-pk.
rec.buttons[1].click();
setImmediate(() => {
  const pkCalls = fetchCalls.filter((c) => String(c.url).includes("/api/picker/"));
  assert.equal(pkCalls.length, 1);
  assert.equal(pkCalls[0].url, "/api/picker/sess-pk?g=5&t=test-token");
  assert.equal(pkCalls[0].init.method, "POST");
  assert.deepEqual(JSON.parse(pkCalls[0].init.body), { cancel: true, capture_seq: 9 });
  assert.equal(rec.statusEl.textContent, "Picker cancelled.");
});
"#,
        );
    }

    #[test]
    fn the_page_follows_a_session_that_ends_and_starts_again() {
        run_page_js_scenario(
            r#"
const h = createHarness();
let live = [];
h.ctx.fetch = () => Promise.resolve({ ok: true, status: 200, json: async () => ({ sessions: live }) });
const session = (gen) => ({ session_id: "sess-a", guest_gen: gen, stream: false, watch_only: false });
(async () => {
  await h.eval(`refresh()`);
  live = [session(1)];
  h.eval(`openSession({ session_id: "sess-a", guest_gen: 1, stream: false, watch_only: false })`);
  live = [];
  await h.eval(`refresh()`);
  assert.equal(h.eval(`sessionEnded`), true);
  live = [session(2)];
  await h.eval(`refresh()`);
  assert.equal(h.eval(`sessionEnded`), false);
  assert.equal(h.eval(`currentGuestGen`), 2);
  live = [session(3)];
  await h.eval(`refresh()`);
  assert.equal(h.eval(`sessionEnded`), false);
  assert.equal(h.eval(`currentGuestGen`), 3);
  console.log("followed");
})().catch((error) => { console.error(error); process.exit(1); });
"#,
        );
    }

    #[test]
    fn late_picker_and_open_url_replies_stay_out_of_the_next_session() {
        run_page_js_scenario(
            r#"
const h = createHarness();
const pending = [];
h.ctx.fetch = (url) => {
  if (String(url).includes("/api/picker/") || String(url).includes("/api/open_url/")) {
    return new Promise((resolve) => pending.push(resolve));
  }
  return Promise.resolve({ ok: true, status: 200, json: async () => ({ sessions: [] }) });
};
const reply = { ok: true, status: 200, json: async () => ({ ok: true, component: "a/.B" }) };
const open = (sid) => h.eval(`
  openSession({ session_id: "${sid}", guest_gen: 1, stream: false, watch_only: false });
  openUrlInput.value = "myapp://item/1";
`);
const submitUrl = () => h.eval(`
  openUrlForm.dispatchEvent({ type: "submit", preventDefault() {} });
`);
const logged = () => h.eval(`eventsList.children.length`);

open("sess-a");
h.eval(`
  showCapabilityPrompt({
    seq: 1,
    trigger: "intent_captured",
    options: [{ kind: "cancel_picker", id: "cancel", capture_seq: 1 }],
  });
`);
h.eval(`capabilityCards.get(1)`).buttons[0].click();
submitUrl();
assert.equal(h.eval(`openUrlGo.disabled`), true);
assert.equal(pending.length, 2);

open("sess-b");
assert.equal(h.eval(`openUrlGo.disabled`), false);
const statusInB = h.eval(`openUrlStatus.textContent`);
for (const resolve of pending.splice(0)) resolve(reply);

setImmediate(() => {
  assert.equal(logged(), 0);
  assert.equal(h.eval(`openUrlStatus.textContent`), statusInB);

  // The same view still gets its result and its button back. (Reopened because
  // the page's initial empty session poll may have ended the mock session.)
  open("sess-c");
  submitUrl();
  pending.shift()(reply);
  setImmediate(() => {
    assert.equal(logged(), 1);
    assert.equal(h.eval(`openUrlGo.disabled`), false);
    assert.match(h.eval(`openUrlStatus.textContent`), /Opened/);
  });
});
"#,
        );
    }

    #[test]
    fn a_tree_read_is_not_listed_and_does_not_ask_for_another_one() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`openSession({ session_id: "s_loop", guest_gen: 1, stream: false, can_annotate: true });
  cancelMirrorFetch();
  onEvent({ kind: "action", cmd: "tree", source: "agent", status: "ok" }, "action");`);
assert.equal(h.eval(`eventsList.children.length`), 0);
assert.equal(h.eval(`mirrorFetchTimer`), null);

h.eval(`onEvent({ kind: "action", cmd: "tree", source: "agent", status: "NO_FRESH_TREE" }, "action")`);
assert.equal(h.eval(`eventsList.children.length`), 1, "a failed read stays visible");
h.eval(`onEvent({ kind: "action", cmd: "tap", source: "agent", status: "ok" }, "action")`);
assert.equal(h.eval(`eventsList.children.length`), 2);
assert.notEqual(h.eval(`mirrorFetchTimer`), null);
"#,
        );
    }

    #[test]
    fn list_cards_fetch_pictures_only_while_the_list_is_open() {
        run_page_js_scenario(
            r#"
const wanted = [];
const row = (id, extra) => Object.assign({ session_id: id, guest_gen: 1, stream: true, app_label: "Shop",
  display: { w: 1080, h: 2400 }, device_name: "Shop · " + id }, extra);
const list = [row("s_a"), row("s_b", { stream: false }), row("s_c", { device_name: "checkout run" })];
const h = createHarness({ fetch: async (url) => {
  if (url.startsWith("/api/thumb/")) {
    wanted.push(url.split("?")[0]);
    return { ok: true, status: 200, blob: async () => new Blob(["png"]) };
  }
  return { ok: true, status: 200, json: async () => ({ sessions: list }) };
} });
await flushMicrotasks(64);
assert.deepEqual(wanted, ["/api/thumb/s_a", "/api/thumb/s_c"]);
assert.equal(h.eval(`grid.children[0]._shot.children[0].tagName`), "IMG");
assert.equal(h.eval(`grid.children[1].disabled`), true);
assert.equal(h.eval(`sessionTitle(sessions[0])`), "Shop");
assert.equal(h.eval(`sessionTitle(sessions[2])`), "checkout run");

h.advanceTimers(2000);
await flushMicrotasks(64);
assert.equal(wanted.length, 2, "a picture is not asked for again on every poll");

h.eval(`openSession(Object.assign({}, sessions[0], { stream: false }))`);
for (let i = 0; i < 10; i++) {
  h.advanceTimers(2000);
  await flushMicrotasks(64);
}
assert.equal(wanted.length, 2, "an open session stops the card pictures");
"#,
        );
    }

    #[test]
    fn mirror_dom_and_annotate_mode_js_behavior() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({
    session_id: "sess-annot",
    guest_gen: 1,
    stream: false,
    watch_only: false,
    can_annotate: true,
    package: "com.example.shop",
    activity: "com.example.shop/.LoginActivity",
    display: { w: 1000, h: 2000 },
  });
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
  mirrorMeta = {
    activity: "com.example.shop/.LoginActivity",
    package: "com.example.shop",
    display: { w: 1000, h: 2000 },
  };
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "android.widget.LinearLayout",
          bounds: "[0,0][1000,2000]",
          visible: true,
          clickable: false,
          children: [
            {
              class: "android.widget.Button",
              resource_id: "com.example.shop:id/btn_login",
              text: "Sign in",
              bounds: "[100,400][900,600]",
              visible: true,
              clickable: true,
              children: [],
            },
            {
              class: "android.widget.TextView",
              text: "Hidden",
              bounds: "[0,0][100,100]",
              visible: false,
              clickable: false,
              children: [],
            },
          ],
        },
      ],
    },
    "com.example.shop/.LoginActivity",
    "com.example.shop",
    { w: 1000, h: 2000 }
  );
  mirrorTreeValid = true;
  renderMirrorDom();
`);

// 1. Preorder Mirror DOM: LinearLayout parent before Button child, invisible node excluded.
assert.equal(h.eval(`mirrorDom.children.length`), 2);
assert.equal(h.eval(`mirrorDom.children[0].attrs.get("data-android-class")`), "android.widget.LinearLayout");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-raydo-node")`), "1");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-android-class")`), "android.widget.Button");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-resource-id")`), "com.example.shop:id/btn_login");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-text")`), "Sign in");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-bounds")`), "[100,400,900,600]");
assert.equal(h.eval(`mirrorDom.children[1].attrs.get("data-clickable")`), "true");
assert.equal(
  h.eval(`mirrorDom.children[1].attrs.get("aria-label")`),
  'Button "Sign in" (id: btn_login) [100,400,900,600] @ com.example.shop/.LoginActivity'
);

// 2. Normal phone interaction still works when Annotate mode is OFF even if target is a mirror node.
h.eval(`
  screenWrap.dispatchEvent({
    type: "pointerdown",
    pointerType: "mouse",
    button: 0,
    pointerId: 1,
    clientX: 50,
    clientY: 50,
    target: mirrorDom.children[1],
    preventDefault() {},
  });
`);
assert.equal(h.createdSockets.length, 1);
assert.equal(h.createdSockets[0].sent.length, 1);
assert.equal(JSON.parse(h.createdSockets[0].sent[0]).t, "touch");
assert.equal(JSON.parse(h.createdSockets[0].sent[0]).phase, "down");

// 3. Turning Annotate mode ON cancels active pointers and pauses guest touch forwarding.
h.eval(`setAnnotMode(true);`);
const sentBeforeAnnot = h.createdSockets[0].sent.length;
h.eval(`
  screenWrap.dispatchEvent({
    type: "pointerdown",
    pointerType: "mouse",
    button: 0,
    pointerId: 2,
    clientX: 50,
    clientY: 50,
    target: mirrorDom.children[1],
    preventDefault() {},
  });
`);
assert.equal(h.createdSockets[0].sent.length, sentBeforeAnnot, "annotating must not send guest touches");
assert.equal(h.eval(`annotPopover.hidden`), false);
assert.equal(h.eval(`annotPending.kind`), "element");
assert.equal(h.eval(`annotPending.nodes.length`), 1);
assert.equal(h.eval(`annotPending.nodes[0].resource_id`), "com.example.shop:id/btn_login");

// 4. Copy for Agent formatting includes id, activity, element metadata, comment, and screenshot path.
const md = h.eval(`
  formatAnnotationsForAgent([
    {
      id: 1,
      kind: "element",
      status: "open",
      activity: "com.example.shop/.LoginActivity",
      bounds: [100, 400, 900, 600],
      nodes: [{ class: "android.widget.Button", resource_id: "com.example.shop:id/btn_login", text: "Sign in", bounds: [100, 400, 900, 600] }],
      comment: "Increase button height to 48dp",
      screenshot_path: "/tmp/raydo/annotations/1.png",
    },
  ])
`);
assert.match(md, /### #1 \[element\] — com\.example\.shop\/\.LoginActivity/);
assert.match(md, /Button · #btn_login · "Sign in" · \[100,400,900,600\]/);
assert.match(md, /Increase button height to 48dp/);
assert.match(md, /\/tmp\/raydo\/annotations\/1\.png/);
"#,
        );
    }

    #[test]
    fn watch_only_without_serve_socket_disables_annotate_and_skips_api_polling() {
        run_page_js_scenario(
            r#"
const requestedUrls = [];
const watchSession = {
  session_id: "sess-watch-only",
  guest_gen: 1,
  stream: true,
  watch_only: true,
  can_annotate: false,
  package: "com.example.watch",
  activity: ".MainActivity",
  display: { w: 1080, h: 1920 },
};
const h = createHarness({
  fetch: async (url) => {
    requestedUrls.push(String(url));
    return { ok: true, status: 200, json: async () => ({ sessions: [watchSession] }) };
  },
});
await flushMicrotasks();
requestedUrls.length = 0;

h.eval(`openSession(${JSON.stringify(watchSession)});`);
h.advanceTimers(1000);
await flushMicrotasks();

assert.equal(h.getEl("btn-annotate").disabled, true);
assert.equal(h.getEl("btn-annotate").title, "Annotations require an interactive raydo serve session");
assert.equal(h.eval(`annotMode`), false);
assert.equal(
  requestedUrls.some((u) => u.includes("/tree") || u.includes("/annotations")),
  false,
  "watch-only session with can_annotate=false must not poll /tree or /annotations: " + JSON.stringify(requestedUrls)
);

// Attempting to enable annotate mode or triggering pageshow still skips tree/annotations fetches.
h.eval(`setAnnotMode(true);`);
h.dispatchWindow("pageshow", { persisted: true });
h.advanceTimers(1000);
await flushMicrotasks();
assert.equal(h.eval(`annotMode`), false);
assert.equal(
  requestedUrls.some((u) => u.includes("/tree") || u.includes("/annotations")),
  false
);
"#,
        );
    }

    #[test]
    fn tree_refresh_coalescing_prevents_starvation_and_aborts_across_sessions() {
        run_page_js_scenario(
            r#"
const sessA = {
  session_id: "sess-a",
  guest_gen: 1,
  stream: false,
  watch_only: false,
  can_annotate: true,
  activity: ".Home",
  display: { w: 1000, h: 2000 },
};
const sessB = {
  session_id: "sess-b",
  guest_gen: 1,
  stream: false,
  watch_only: false,
  can_annotate: true,
  activity: ".Settings",
  display: { w: 1000, h: 2000 },
};
const calls = [];
const h = createHarness({
  fetch: (url, init) => {
    const u = String(url);
    if (u.includes("/tree")) {
      let resolveResp;
      const p = new Promise((resolve, reject) => {
        resolveResp = resolve;
        if (init && init.signal) {
          init.signal.addEventListener("abort", () => reject(new Error("aborted")));
        }
      });
      calls.push({ url: u, signal: init && init.signal, resolve: resolveResp });
      return p;
    }
    return Promise.resolve({
      ok: true,
      status: 200,
      json: async () => ({ ok: true, annotations: [], sessions: [sessA, sessB] }),
    });
  },
});
await flushMicrotasks();

h.eval(`openSession(${JSON.stringify(sessA)});`);
// Clear initial openSession scheduled fetch (150ms) first, then resolve it.
h.advanceTimers(200);
assert.equal(calls.length, 1);
calls[0].resolve({
  ok: true,
  status: 200,
  json: async () => ({ ok: true, tree: { nodes: [] }, activity: ".Home", display: { w: 1000, h: 2000 } }),
});
await flushMicrotasks();

// 1. Continuous 100ms frame updates (10 fps) calling scheduleTreeRefresh(500) must NOT starve!
for (let i = 0; i < 5; i++) {
  h.eval(`scheduleTreeRefresh(500);`);
  h.advanceTimers(100);
}
assert.equal(calls.length, 2, "coalesced 500ms timer must fire on time under 100ms frame cadence");

// 2. Session switch while Session A's tree fetch is still in flight aborts Session A and lets Session B fetch cleanly.
assert.equal(calls[1].signal.aborted, false);
h.eval(`openSession(${JSON.stringify(sessB)});`);
assert.equal(calls[1].signal.aborted, true, "switching sessions must abort prior tree fetch");
await flushMicrotasks();

// Urgent trigger (delay=50) pulls openSession's 150ms deadline forward to 50ms.
h.eval(`scheduleTreeRefresh(50, true);`);
h.advanceTimers(50);
assert.equal(calls.length, 3, "Session B fetch must not be blocked by Session A in-flight state and urgent delay pulls deadline forward");
assert.match(calls[2].url, /\/api\/tree\/sess-b/);
"#,
        );
    }

    #[test]
    fn stale_tree_response_does_not_clobber_live_activity_and_invalidates_mirror_dom() {
        run_page_js_scenario(
            r#"
const sessAct = {
  session_id: "sess-act",
  guest_gen: 1,
  stream: false,
  watch_only: false,
  can_annotate: true,
  package: "com.example.app",
  activity: ".OldActivity",
  display: { w: 1000, h: 2000 },
};
const treeRequests = [];
const h = createHarness({
  fetch: (url) => {
    const u = String(url);
    if (u.includes("/tree")) {
      return new Promise((resolve) => { treeRequests.push({ url: u, resolve }); });
    }
    return Promise.resolve({
      ok: true,
      status: 200,
      json: async () => ({ ok: true, annotations: [], sessions: [sessAct] }),
    });
  },
});
await flushMicrotasks();

h.eval(`
  openSession(${JSON.stringify(sessAct)});
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
`);

// Initial tree fetch fires and loads OldActivity nodes.
h.advanceTimers(200);
assert.equal(treeRequests.length, 1);
treeRequests[0].resolve({
  ok: true,
  status: 200,
  json: async () => ({
    ok: true,
    activity: ".OldActivity",
    package: "com.example.app",
    display: { w: 1000, h: 2000 },
    tree: {
      nodes: [
        { class: "android.widget.Button", text: "Old", bounds: "[100,400][900,600]", visible: true, clickable: true, children: [] },
      ],
    },
  }),
});
await flushMicrotasks();
assert.equal(h.eval(`mirrorTreeValid`), true);
assert.equal(h.eval(`mirrorNodes.length`), 1);
assert.equal(h.getEl("dactivity").textContent, ".OldActivity");

// Start a second tree fetch while still on OldActivity, then live activity changes to NewActivity before it returns.
h.eval(`fetchTreeNow();`);
assert.equal(treeRequests.length, 2);

// Simulate live activity event arriving (onEvent(ev, kind)).
h.eval(`onEvent({ activity: ".NewActivity" }, "activity");`);
assert.equal(h.getEl("dactivity").textContent, ".NewActivity");
assert.equal(h.eval(`mirrorTreeValid`), false, "activity change must immediately invalidate cached Mirror DOM");
assert.equal(h.eval(`mirrorNodes.length`), 0);
assert.equal(h.getEl("mirror-dom").children.length, 0);

// Picking while tree is invalidated falls back to coordinate-only selection (no stale OldActivity nodes).
h.eval(`
  setAnnotMode(true);
  screenWrap.dispatchEvent({
    type: "pointerdown",
    pointerType: "mouse",
    button: 0,
    pointerId: 9,
    clientX: 50,
    clientY: 50,
    target: screenWrap,
    preventDefault() {},
  });
`);
assert.equal(h.eval(`annotPending.kind`), "element");
assert.equal(h.eval(`annotPending.nodes.length`), 0, "must not attach stale nodes before new tree arrives");
assert.equal(h.eval(`annotPending.activity`), ".NewActivity");
h.eval(`closeAnnotPopover();`);

// Now the stale OldActivity tree response arrives — it must be discarded and must NOT clobber #dactivity!
treeRequests[1].resolve({
  ok: true,
  status: 200,
  json: async () => ({
    ok: true,
    activity: ".OldActivity",
    package: "com.example.app",
    display: { w: 1000, h: 2000 },
    tree: {
      nodes: [
        { class: "android.widget.Button", text: "Stale", bounds: "[100,400][900,600]", visible: true, clickable: true, children: [] },
      ],
    },
  }),
});
await flushMicrotasks();
assert.equal(h.getEl("dactivity").textContent, ".NewActivity");
assert.equal(h.eval(`mirrorTreeValid`), false);
assert.equal(h.eval(`mirrorNodes.length`), 0);
"#,
        );
    }

    #[test]
    fn snapshot_at_selection_oversized_png_fallback_draft_isolation_and_outcome_unknown() {
        run_page_js_scenario(
            r#"
const sess1 = {
  session_id: "sess-1",
  guest_gen: 1,
  stream: false,
  watch_only: false,
  can_annotate: true,
  activity: ".Main",
  display: { w: 1000, h: 2000 },
};
const sess2 = {
  session_id: "sess-2",
  guest_gen: 1,
  stream: false,
  watch_only: false,
  can_annotate: true,
  activity: ".Other",
  display: { w: 1000, h: 2000 },
};
const postRequests = [];
const serverAnnotations = [];
let listFetchCount = 0;
const h = createHarness({
  fetch: (url, init) => {
    const u = String(url);
    if (u.includes("/annotations") && init && init.method === "POST") {
      return new Promise((resolve) => {
        postRequests.push({
          url: u,
          body: JSON.parse(init.body),
          resolve,
        });
      });
    }
    if (u.includes("/annotations")) {
      listFetchCount++;
      return Promise.resolve({
        ok: true,
        status: 200,
        json: async () => ({ ok: true, annotations: serverAnnotations.slice() }),
      });
    }
    return Promise.resolve({
      ok: true,
      status: 200,
      json: async () => ({ ok: true, sessions: [sess1, sess2], tree: { nodes: [] } }),
    });
  },
});
await flushMicrotasks();

h.eval(`
  openSession(${JSON.stringify(sess1)});
  frame.width = 1000;
  frame.height = 2000;
  frame._snapTag = "frame-at-selection";
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
  setAnnotMode(true);
`);

// 1. Snapshot is captured at selection completion, NOT at Add time.
h.eval(`
  screenWrap.dispatchEvent({
    type: "pointerdown",
    pointerType: "mouse",
    button: 0,
    pointerId: 1,
    clientX: 50,
    clientY: 50,
    target: screenWrap,
    preventDefault() {},
  });
  // Live frame mutates before the user finishes typing & clicks Add.
  frame._snapTag = "later-frame";
  annotComment.value = "Draft 1";
`);

// 2. Oversized (>4 MiB decoded) PNG triggers inline error + Save without screenshot fallback.
const hugeBase64 = "A".repeat(Math.ceil((4 * 1024 * 1024 + 32) * 4 / 3));
h.setCanvasToDataUrl(() => "data:image/png;base64," + hugeBase64);
h.eval(`submitAnnotation(false);`);
await flushMicrotasks();
assert.equal(postRequests.length, 0, "oversized PNG must be blocked before POST");
assert.equal(h.getEl("annot-pop-err").hidden, false);
assert.match(h.getEl("annot-pop-err").textContent, /4 MiB/);
assert.equal(h.getEl("annot-submit-no-shot").hidden, false);

// Clicking "Save without screenshot" submits with no image_png_base64.
h.getEl("annot-submit-no-shot").click();
await flushMicrotasks();
assert.equal(postRequests.length, 1);
assert.equal("image_png_base64" in postRequests[0].body, false);

// Reset to normal PNG encoder; verify Draft 1 vs Draft 2 isolation while Draft 1 is still in flight.
h.setCanvasToDataUrl(null);
h.eval(`
  closeAnnotPopover();
  frame._snapTag = "frame-for-draft-2";
  screenWrap.dispatchEvent({
    type: "pointerdown",
    pointerType: "mouse",
    button: 0,
    pointerId: 2,
    clientX: 50,
    clientY: 50,
    target: screenWrap,
    preventDefault() {},
  });
  frame._snapTag = "frame-after-draft-2";
  annotComment.value = "Draft 2";
`);
const draft2Id = h.eval(`annotPending.draftId`);

// Draft 1 settles while Draft 2's popover is open: must NOT close Draft 2 popover, but still adds #1 to annotItems.
const created1 = {
  id: 1,
  kind: "element",
  status: "open",
  comment: "Draft 1",
  bounds: [490, 490, 510, 510],
  nodes: [],
};
serverAnnotations.push(created1);
postRequests[0].resolve({
  ok: true,
  status: 200,
  json: async () => ({
    ok: true,
    annotation: created1,
  }),
});
await flushMicrotasks();
assert.equal(h.getEl("annot-popover").hidden, false, "late Draft 1 completion must not close Draft 2 popover");
assert.equal(h.eval(`annotPending && annotPending.draftId`), draft2Id);
assert.equal(h.eval(`annotItems.some((a) => a.id === 1)`), true);

// Submitting Draft 2 uses the captured "frame-for-draft-2" snapshot, not "frame-after-draft-2".
h.eval(`submitAnnotation(false);`);
await flushMicrotasks();
assert.equal(postRequests.length, 2);
const decodedPng = Buffer.from(postRequests[1].body.image_png_base64, "base64").toString("utf8");
assert.equal(decodedPng, "png:frame-for-draft-2");

// 3. 504 OUTCOME_UNKNOWN refreshes annotation list and shows clear notice without falsely closing popover.
const listBeforeUnknown = listFetchCount;
postRequests[1].resolve({
  ok: false,
  status: 504,
  json: async () => ({
    ok: false,
    code: "OUTCOME_UNKNOWN",
    outcome_unknown: true,
    error: "daemon connection closed after writing request",
  }),
});
await flushMicrotasks();
assert.equal(h.getEl("annot-popover").hidden, false);
assert.match(h.getEl("annot-pop-err").textContent, /outcome unknown/i);
assert.match(h.getEl("annot-panel-msg").textContent, /timed out/i);
assert.ok(listFetchCount > listBeforeUnknown, "OUTCOME_UNKNOWN must refresh the annotation list");

// 4. Late 409 from Session 1 after switching to Session 2 must NOT end Session 2.
h.eval(`submitAnnotation(true);`);
await flushMicrotasks();
assert.equal(postRequests.length, 3);
h.eval(`openSession(${JSON.stringify(sess2)});`);
postRequests[2].resolve({
  ok: false,
  status: 409,
  json: async () => ({ ok: false, code: "SESSION_REPLACED" }),
});
await flushMicrotasks();
assert.equal(h.eval(`current.session_id`), "sess-2");
assert.equal(h.eval(`sessionEnded`), false, "late 409 from Session 1 must not mark Session 2 ended");
"#,
        );
    }

    /// Annotation session whose `/api/annotations` requests stay pending until
    /// the scenario answers them, so reply order and loss are explicit.
    const ANNOT_PENDING_SERVER_JS: &str = r#"
const sess = {
  session_id: "sess-r", guest_gen: 1, stream: false, watch_only: false,
  can_annotate: true, activity: ".Main", display: { w: 1000, h: 2000 },
};
const pending = [];
const reply = (status, body) => ({ ok: status < 300, status, json: async () => body });
const unreadable = (status) => ({
  ok: status < 300, status, json: async () => { throw new SyntaxError("truncated body"); },
});
const h = createHarness({
  fetch: (url, init) => {
    if (String(url).includes("/annotations")) {
      return new Promise((resolve, reject) => pending.push({
        method: (init && init.method) || "GET",
        body: init && init.body ? JSON.parse(init.body) : null,
        signal: init && init.signal,
        resolve, reject,
      }));
    }
    return Promise.resolve(reply(200, { ok: true, sessions: [sess], tree: { nodes: [] } }));
  },
});
const settle = () => flushMicrotasks(64);
const count = (method) => pending.filter((p) => p.method === method).length;
function take(method) {
  const i = pending.findIndex((p) => p.method === method);
  assert.ok(i >= 0, "no pending " + method + " request");
  return pending.splice(i, 1)[0];
}
const lost = () => new TypeError("Failed to fetch");
const list = (...items) => reply(200, { ok: true, annotations: items });
const item = (id, comment, extra) => Object.assign(
  { id, kind: "element", status: "open", comment, bounds: [481, 487, 529, 535], nodes: [] }, extra);
const panel = () => h.getEl("annot-panel-msg").textContent;
const popErr = () => h.getEl("annot-pop-err").textContent;
const popOpen = () => !h.getEl("annot-popover").hidden;
const ids = () => h.eval(`annotItems.map((a) => a.id).join(",")`);
function pointer(type, x, y) {
  h.eval(`screenWrap.dispatchEvent({
    type: "${type}", pointerType: "mouse", button: 0, pointerId: 1,
    clientX: ${x}, clientY: ${y}, target: screenWrap, preventDefault() {},
  });`);
}
async function start(...items) {
  h.eval(`
    openSession(${JSON.stringify(sess)});
    frame.width = 1000; frame.height = 2000;
    frameSize = { w: 1000, h: 2000 }; display = { w: 1000, h: 2000 };
    setAnnotMode(true);
  `);
  while (count("GET")) take("GET").resolve(list(...items));
  await settle();
}
// Picks a point on the screen, types `comment` and returns the bounds used.
function draft(comment) {
  pointer("pointerdown", 50, 50);
  h.getEl("annot-comment").value = comment;
  return h.eval(`annotPending.bounds`);
}
async function add() {
  h.eval(`submitAnnotation(false);`);
  await settle();
}
"#;

    fn run_annot_scenario(test_body: &str) {
        run_page_js_scenario(&format!("{ANNOT_PENDING_SERVER_JS}{test_body}"));
    }

    #[test]
    fn unconfirmed_mutations_report_refreshed_only_after_the_list_get_succeeds() {
        run_annot_scenario(
            r#"
await start(item(1, "one"));
const cases = [
  ["resolveAnnotation(1)", "POST", /Resolve outcome unknown/],
  ["deleteAnnotation(1)", "DELETE", /Delete outcome unknown/],
  ["clearAnnotations()", "POST", /Clear outcome unknown/],
];
const failures = [
  (get) => get.reject(lost()),
  (get) => get.resolve(reply(502, { ok: false })),
  (get) => get.resolve(unreadable(200)),
  (get) => get.resolve(reply(200, { ok: true })),
];
// Lost reply, unreadable success body and 504 all leave the outcome unknown.
const losses = [
  (m) => m.reject(lost()),
  (m) => m.resolve(unreadable(200)),
  (m) => m.resolve(reply(504, { ok: false, code: "OUTCOME_UNKNOWN", outcome_unknown: true })),
];
for (const [call, method, label] of cases) {
  for (const lose of losses) {
    for (const fail of failures) {
      h.eval(call);
      await settle();
      lose(take(method));
      await settle();
      assert.match(panel(), label);
      assert.doesNotMatch(panel(), /Refreshed list/, "GET still pending");
      assert.equal(count("GET"), 1);
      fail(take("GET"));
      await settle();
      assert.match(panel(), label);
      assert.match(panel(), /Could not refresh the list, so its current state is unknown/);
      assert.doesNotMatch(panel(), /Refreshed list/);
      assert.equal(ids(), "1", "a failed refresh keeps the old list on screen");
    }
    h.eval(call);
    await settle();
    lose(take(method));
    await settle();
    take("GET").resolve(list(item(1, "one")));
    await settle();
    assert.match(panel(), label);
    assert.match(panel(), /Refreshed list\./);
  }
}

// An explicit rejection is not "unknown": no reconciliation.
for (const [call, method] of cases) {
  h.eval(`showAnnotPanelNotice("")`);
  h.eval(call);
  await settle();
  take(method).resolve(reply(400, { ok: false, code: "INVALID_ARGUMENT", error: "no" }));
  await settle();
  assert.equal(count("GET"), 0);
  assert.equal(panel(), "");
}
"#,
        );
    }

    #[test]
    fn lost_add_acknowledgement_reconciles_without_duplicating_or_losing_the_draft() {
        run_annot_scenario(
            r#"
await start();

// 1. Stored, reply lost: the refreshed list closes the draft, nothing is resent.
let bounds = draft("  stored but unacknowledged ");
await add();
// Takes the pending Add, loses its reply and returns its request id.
async function loseAdd() {
  const sent = take("POST");
  sent.reject(lost());
  await settle();
  return sent.body.request_id;
}
const first = await loseAdd();
assert.match(first, /^view-[0-9a-f]{32}$/);
assert.equal(h.getEl("annot-submit").disabled, true, "Add stays disabled while reconciling");
await add();
assert.equal(count("POST"), 0);
assert.match(panel(), /was not confirmed/);
assert.doesNotMatch(panel(), /Refreshed list/);
const old = item(1, "stored but unacknowledged", { bounds, request_id: first });
take("GET").resolve(list(old));
await settle();
while (count("GET")) take("GET").resolve(list(old));
await settle();
assert.equal(popOpen(), false);
assert.equal(count("POST"), 0);
assert.equal(ids(), "1");
assert.match(panel(), /#1 was saved/);

// 2. Unreadable success body, refresh fails: draft kept, retry checks first.
bounds = draft("second");
await add();
const unread = take("POST");
const second = unread.body.request_id;
assert.notEqual(second, first, "each draft has its own request id");
unread.resolve(unreadable(200));
await settle();
take("GET").reject(lost());
await settle();
assert.equal(popOpen(), true);
assert.equal(h.getEl("annot-comment").value, "second");
assert.equal(h.getEl("annot-submit").disabled, false);
assert.match(popErr(), /outcome unknown/i);
assert.match(popErr(), /Could not refresh the list/);
await add();
assert.equal(count("POST"), 0, "retry must look at the list before sending");
take("GET").reject(lost());
await settle();
assert.equal(count("POST"), 0, "nothing is resent while the list is unreadable");
assert.match(popErr(), /nothing was resent/);
assert.equal(h.getEl("annot-submit").disabled, false);
// The first attempt landed late: the retry finds it and does not duplicate it.
await add();
const two = item(2, "second", { bounds, request_id: second });
take("GET").resolve(list(old, two));
await settle();
while (count("GET")) take("GET").resolve(list(old, two));
await settle();
assert.equal(count("POST"), 0);
assert.equal(popOpen(), false);
assert.equal(ids(), "1,2");

// 3. Never stored: identical items from earlier drafts or another client do not
// count, so the retry sends, under the same request id.
let saved = [old, two];
bounds = draft("second");
await add();
const third = await loseAdd();
const foreign = item(3, "second", { bounds, request_id: "view-someone-else" });
const unkeyed = item(4, "second", { bounds });
saved = saved.concat(foreign, unkeyed);
take("GET").resolve(list(...saved));
await settle();
assert.equal(popOpen(), true, "another client's identical item is not this Add");
assert.match(popErr(), /not shown yet/);
assert.doesNotMatch(panel(), /was saved/);
await add();
take("GET").resolve(list(...saved));
await settle();
assert.equal(count("POST"), 1);
assert.equal(pending.find((p) => p.method === "POST").body.request_id, third);
saved = saved.concat(item(5, "second", { bounds, request_id: third }));
take("POST").resolve(reply(200, { ok: true, annotation: saved[4] }));
await settle();
while (count("GET")) take("GET").resolve(list(...saved));
await settle();
assert.equal(popOpen(), false);
assert.equal(ids(), "1,2,3,4,5");

// 4. Text edited after the lost reply: the edit is kept, then saved on request.
bounds = draft("before edit");
await add();
const fourth = await loseAdd();
take("GET").resolve(list(...saved));
await settle();
h.getEl("annot-comment").value = "after edit";
saved = saved.concat(item(6, "before edit", { bounds, request_id: fourth }));
await add();
take("GET").resolve(list(...saved));
await settle();
assert.equal(count("POST"), 0);
assert.equal(popOpen(), true);
assert.equal(h.getEl("annot-comment").value, "after edit");
assert.match(popErr(), /saved as #6/);
await add();
const edited = take("POST").body;
assert.equal(edited.comment, "after edit");
assert.notEqual(edited.request_id, fourth, "the edited text is a new annotation");

// 5. Explicit rejection stays a rejection.
h.eval(`closeAnnotPopover()`);
pending.length = 0;
draft("rejected");
await add();
take("POST").resolve(reply(400, { ok: false, error: "annotation limit reached" }));
await settle();
assert.equal(count("GET"), 0);
assert.equal(popErr(), "annotation limit reached");
await add();
assert.equal(count("POST"), 1, "a rejected draft is resent without a list check");
"#,
        );
    }

    #[test]
    fn late_list_and_mutation_replies_cannot_drop_or_revive_annotations() {
        run_annot_scenario(
            r#"
const newer = item(2, "accepted after clear");
const accepted = reply(200, { ok: true, annotation: newer });
const cleared = reply(200, { ok: true, cleared: 1 });
async function clearThenAdd() {
  h.eval(`closeAnnotPopover(); clearAnnotations();`);
  await settle();
  draft("accepted after clear");
  await add();
  const clear = take("POST");
  assert.equal(clear.body.action, "clear");
  const added = take("POST");
  assert.equal(added.body.action, "add");
  return { clear, added };
}

// 1. Server: Clear then Add. The Add reply and its list GET arrive first.
await start(item(1, "old"));
let { clear, added } = await clearThenAdd();
added.resolve(accepted);
await settle();
take("GET").resolve(list(newer));
await settle();
clear.resolve(cleared);
await settle();
assert.equal(ids(), "2", "late Clear reply must keep the newer item");
take("GET").resolve(list(newer));
await settle();
assert.equal(ids(), "2");

// 2. Same order, and the reload after Clear fails: still kept, and flagged.
h.eval(`annotItems = [${JSON.stringify(item(1, "old"))}]`);
({ clear, added } = await clearThenAdd());
added.resolve(accepted);
await settle();
take("GET").resolve(list(newer));
await settle();
clear.resolve(cleared);
await settle();
take("GET").reject(lost());
await settle();
assert.equal(ids(), "2");
assert.match(panel(), /could not be refreshed; it may be out of date/);

// 3. Server: Add then Clear, Add reply last. The reload drops the cleared item.
pending.length = 0;
h.eval(`annotItems = [${JSON.stringify(item(1, "old"))}]`);
({ clear, added } = await clearThenAdd());
clear.resolve(cleared);
await settle();
const afterClear = take("GET");
added.resolve(accepted);
await settle();
afterClear.resolve(list(newer)); // stale snapshot from before the Clear
await settle();
while (count("GET")) take("GET").resolve(list());
await settle();
assert.equal(ids(), "");

// 4. A GET sent before a mutation reply cannot overwrite it; it is reissued.
pending.length = 0;
h.eval(`annotItems = [${JSON.stringify(item(1, "old"))}]; setAsideTab("annotations");`);
await settle();
const early = take("GET");
h.eval(`deleteAnnotation(1)`);
await settle();
take("DELETE").resolve(reply(200, { ok: true }));
await settle();
const reload = take("GET");
reload.resolve(list());
await settle();
early.resolve(list(item(1, "old")));
await settle();
assert.equal(ids(), "", "superseded GET must not revive a deleted item");
"#,
        );
    }

    #[test]
    fn annotation_gesture_is_discarded_when_the_screen_changes_mid_drag() {
        run_annot_scenario(
            r#"
await start();
const screenMsg = h.getEl("annot-screen-msg");
h.eval(`setAsideTab("activity")`);
const changes = {
  rotateEvent: `onEvent({ kind: "action", cmd: "rotate", status: "ok" }, "action")`,
  frameSize: `screenEpoch += 1; invalidateMirrorTree(true)`,
  rotatePending: `pendingRotate = { minSeq: 1, expectedW: 0, expectedH: 0, awaitingReply: true }`,
};
for (const tool of ["box", "draw"]) {
  for (const [name, change] of Object.entries(changes)) {
    h.eval(`pendingRotate = null; showAnnotScreenNotice(""); setAnnotTool("${tool}")`);
    pointer("pointerdown", 10, 10);
    pointer("pointermove", 60, 60);
    h.eval(change);
    pointer("pointerup", 60, 60);
    const at = tool + " / " + name;
    assert.equal(h.eval(`annotDraft`), null, at);
    assert.equal(h.eval(`annotPending`), null, at);
    assert.equal(popOpen(), false, at);
    assert.match(screenMsg.textContent, /gesture; it was discarded/, at);
    assert.equal(screenMsg.hidden, false, at);
    assert.equal(panel(), "", at + ": not left in the hidden Annotations pane");
    assert.equal(h.eval(`asideTab`), "activity", at);
  }
  // An unchanged screen completes, and a later change leaves that draft alone.
  h.eval(`pendingRotate = null; setAnnotTool("${tool}")`);
  pointer("pointerdown", 10, 10);
  assert.equal(screenMsg.hidden, true, "the next gesture clears the notice");
  pointer("pointermove", 60, 60);
  pointer("pointerup", 60, 60);
  assert.equal(popOpen(), true, tool);
  const before = h.eval(`JSON.stringify([annotPending.bounds, annotPending.display])`);
  h.eval(changes.rotateEvent);
  assert.equal(popOpen(), true, tool);
  assert.equal(h.eval(`JSON.stringify([annotPending.bounds, annotPending.display])`), before);
  h.eval(`closeAnnotPopover()`);
}
// Leaving annotate mode clears it too.
pointer("pointerdown", 10, 10);
h.eval(changes.frameSize);
pointer("pointerup", 60, 60);
assert.equal(screenMsg.hidden, false);
h.eval(`setAnnotMode(false)`);
assert.equal(screenMsg.hidden, true);
assert.equal(screenMsg.textContent, "");
"#,
        );
    }

    #[test]
    fn screen_notice_sits_beside_the_screen_not_in_an_aside_pane() {
        let at = |needle: &str| PAGE.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
        let notice = at(r#"id="annot-screen-msg" role="status""#);
        assert!(at(r#"id="screenwrap""#) < notice);
        assert!(notice < at("<aside"));
    }

    #[test]
    fn a_deduplicated_add_reply_finishes_the_draft_without_a_second_item() {
        run_annot_scenario(
            r#"
await start();
// Loses the first Add while it can still commit, then retries it.
async function lostThenRetried(comment) {
  const bounds = draft(comment);
  await add();
  const first = take("POST");
  first.reject(lost());
  await settle();
  take("GET").resolve(list(...saved));
  await settle();
  await add();
  take("GET").resolve(list(...saved)); // still not there
  await settle();
  const retry = take("POST");
  assert.equal(retry.body.request_id, first.body.request_id, "a retry reuses the id");
  return { bounds, retry, id: retry.body.request_id };
}
const dedup = (extra) => reply(200, Object.assign({ ok: true, deduplicated: true }, extra));
async function drain() {
  while (count("GET")) take("GET").resolve(list(...saved));
  await settle();
}
let saved = [];

// 1. The first attempt won: the retry is answered with it.
let r = await lostThenRetried("one");
saved = [item(1, "one", { bounds: r.bounds, request_id: r.id })];
r.retry.resolve(dedup({ annotation: saved[0] }));
await settle();
await drain();
assert.equal(popOpen(), false);
assert.equal(ids(), "1");
assert.match(panel(), /#1 was saved \(by an earlier attempt\)/);

// 2. The first attempt won with older text: the edit stays open under a new id.
let bounds = draft("old text");
await add();
let post = take("POST");
const oldId = post.body.request_id;
post.reject(lost());
await settle();
take("GET").resolve(list(...saved));
await settle();
h.getEl("annot-comment").value = "new text";
await add();
take("GET").resolve(list(...saved));
await settle();
post = take("POST");
assert.equal(post.body.request_id, oldId);
assert.equal(post.body.comment, "new text");
saved = saved.concat(item(2, "old text", { bounds, request_id: oldId }));
post.resolve(dedup({ annotation: saved[1] }));
await settle();
await drain();
assert.equal(popOpen(), true);
assert.equal(h.getEl("annot-comment").value, "new text");
assert.match(popErr(), /saved as #2/);
assert.equal(h.getEl("annot-submit").disabled, false);
assert.equal(ids(), "1,2");
await add();
post = take("POST");
assert.notEqual(post.body.request_id, oldId);
saved = saved.concat(item(3, "new text", { bounds, request_id: post.body.request_id }));
post.resolve(reply(200, { ok: true, annotation: saved[2] }));
await settle();
await drain();
assert.equal(popOpen(), false);
assert.equal(ids(), "1,2,3");

// 3. The first attempt was stored and removed again: nothing is revived.
r = await lostThenRetried("gone");
r.retry.resolve(dedup({ removed: true, id: 4 }));
await settle();
await drain();
assert.equal(ids(), "1,2,3");
assert.equal(popOpen(), true);
assert.match(popErr(), /saved as #4 and has since been removed/);
assert.equal(h.getEl("annot-submit").disabled, false);
await add();
assert.equal(count("GET"), 0);
assert.notEqual(take("POST").body.request_id, r.id);
"#,
        );
    }

    #[test]
    fn a_stalled_list_get_does_not_keep_the_draft_locked() {
        run_annot_scenario(
            r#"
await start();
const bounds = draft("stalled");
await add();
const post = take("POST");
post.reject(lost());
await settle();
const stalled = take("GET");
// What fetch does when its signal aborts.
stalled.signal.addEventListener("abort", () => stalled.reject(new Error("AbortError")));
assert.equal(h.getEl("annot-submit").disabled, true);
h.eval(`setAsideTab("annotations")`);
await settle();
assert.equal(stalled.signal.aborted, true, "the superseded GET is aborted");
const newer = take("GET");
assert.equal(newer.signal.aborted, false);
newer.resolve(list(item(1, "stalled", { bounds, request_id: post.body.request_id })));
await settle();
while (count("GET")) take("GET").resolve(list(item(1, "stalled", { bounds, request_id: post.body.request_id })));
await settle();
assert.equal(popOpen(), false);
assert.match(panel(), /#1 was saved/);
assert.equal(ids(), "1");
"#,
        );
    }

    #[test]
    fn session_snapshots_do_not_overwrite_activity_reported_by_the_event_stream() {
        run_page_js_scenario(
            r#"
const sess = {
  session_id: "sess-o", guest_gen: 1, stream: true, watch_only: false,
  can_annotate: false, activity: ".Login", display: { w: 1000, h: 2000 },
};
const polls = [];
const h = createHarness({
  fetch: (url) => String(url).includes("/api/sessions")
    ? new Promise((resolve) => polls.push(resolve))
    : new Promise(() => {}),
});
const snapshot = (extra) => ({
  ok: true, status: 200,
  json: async () => ({ sessions: [Object.assign({}, sess, extra)] }),
});
async function poll(extra) {
  h.eval(`refresh()`);
  polls.pop()(snapshot(extra));
  await flushMicrotasks();
}
const activity = () => h.eval(`[liveActivity, current.activity, $("dactivity").textContent].join(" ")`);
const all = (name) => [name, name, name].join(" ");
h.eval(`openSession(${JSON.stringify(sess)})`);
const events = h.createdEventSources[0];

// Before the stream reports anything, a snapshot may move the view.
await poll({ activity: ".Splash" });
assert.equal(activity(), all(".Splash"));

// A poll captured before the event, completing after it.
h.eval(`refresh()`);
const older = polls.pop();
events.emit("ev", { kind: "activity", event: { kind: "activity", activity: ".Home" } });
older(snapshot({ activity: ".Login" }));
await flushMicrotasks();
assert.equal(activity(), all(".Home"));
// The registry trails the event, so a later poll is no newer evidence.
await poll({ activity: ".Login" });
assert.equal(activity(), all(".Home"));
events.emit("state", { guest_gen: 1, connected: true, entry: { activity: ".Login" } });
assert.equal(activity(), all(".Home"));

// After any gap in the stream, snapshots resynchronize the view.
const gaps = [
  () => events.emit("lag", { missed: 3 }),
  () => events.onerror(),
  () => events.emit("state", { guest_gen: 1, connected: false, entry: {} }),
];
for (const [i, gap] of gaps.entries()) {
  events.emit("ev", { kind: "activity", event: { activity: ".Home" } });
  gap();
  await poll({ activity: ".After" + i });
  assert.equal(activity(), all(".After" + i));
}
events.emit("ev", { kind: "activity", event: { activity: ".Home" } });
await poll({ activity: ".Disconnected", connected: false });
assert.equal(activity(), all(".Disconnected"));
"#,
        );
    }

    #[test]
    fn a_tree_sized_differently_from_the_live_display_stays_stale() {
        run_page_js_scenario(
            r#"
const sess = {
  session_id: "sess-d", guest_gen: 1, stream: false, watch_only: false,
  can_annotate: true, activity: ".Main", display: { w: 1000, h: 2000 },
};
let treeDisplay = { w: 1000, h: 2000 };
const h = createHarness({
  fetch: async (url) => ({
    ok: true, status: 200,
    json: async () => String(url).includes("/tree")
      ? { ok: true, activity: ".Main", display: treeDisplay,
          tree: { nodes: [{ class: "V", bounds: "[500,900][700,1100]", visible: true, children: [] }] } }
      : { ok: true, annotations: [], sessions: [sess] },
  }),
});
await flushMicrotasks();
h.eval(`openSession(${JSON.stringify(sess)}); frameSize = { w: 500, h: 1000 };`);
h.advanceTimers(200);
await flushMicrotasks();
assert.equal(h.eval(`mirrorTreeValid`), true, "a scaled frame is not a size mismatch");
for (const size of [{ w: 1200, h: 2400 }, { w: 1000, h: 2400 }, { w: 800, h: 2000 }]) {
  treeDisplay = size;
  h.eval(`fetchTreeNow()`);
  await flushMicrotasks();
  assert.equal(h.eval(`mirrorTreeValid`), false, JSON.stringify(size));
  assert.equal(h.eval(`mirrorNodes.length`), 0);
}
// Accepted once the live display reports the same size.
h.eval(`display = { w: 800, h: 2000 }`);
h.advanceTimers(400);
await flushMicrotasks();
assert.equal(h.eval(`mirrorTreeValid`), true);
"#,
        );
    }

    #[test]
    fn copy_stays_disabled_while_any_clear_is_pending() {
        run_annot_scenario(
            r#"
await start(item(1, "one"));
const copyAll = h.getEl("btn-annot-copy-all"), copyTool = h.getEl("btn-annot-copy");
const disabled = () => [copyAll.disabled, copyTool.disabled];
async function sendClear() {
  h.eval(`clearAnnotations()`);
  await settle();
  return take("POST");
}
async function reload(...items) {
  h.eval(`setAsideTab("annotations")`);
  await settle();
  take("GET").resolve(list(...items));
  await settle();
}
const first = await sendClear();
assert.deepEqual(disabled(), [true, true], "first Clear pending");
const second = await sendClear();
first.resolve(reply(200, { ok: true, cleared: 1 }));
await settle();
take("GET").resolve(list(item(2, "two")));
await settle();
assert.equal(ids(), "2");
assert.deepEqual(disabled(), [true, true], "a list cannot verify while a Clear is pending");
await reload(item(2, "two"));
assert.deepEqual(disabled(), [true, true]);
// The rejected second Clear leaves the earlier mark; a fresh list lifts it.
second.resolve(reply(400, { ok: false, error: "no" }));
await settle();
take("GET").resolve(list(item(2, "two")));
await settle();
assert.deepEqual(disabled(), [false, false]);

// A reply for a session that is gone does not disturb the next one's count.
const stale = await sendClear();
await start(item(1, "one"));
const live = await sendClear();
stale.resolve(reply(200, { ok: true }));
await settle();
assert.equal(h.eval(`annotClearsPending`), 1);
assert.deepEqual(disabled(), [true, true]);
"#,
        );
    }

    #[test]
    fn comment_edited_while_add_is_pending_is_kept() {
        run_annot_scenario(
            r#"
await start();
draft("sent text");
await add();
const first = take("POST");
h.getEl("annot-comment").value = "edited while pending";
const saved = item(1, "sent text", { request_id: first.body.request_id });
first.resolve(reply(200, { ok: true, annotation: saved }));
await settle();
take("GET").resolve(list(saved));
await settle();
assert.equal(popOpen(), true);
assert.equal(h.getEl("annot-comment").value, "edited while pending");
assert.match(popErr(), /saved as #1/);
assert.equal(h.getEl("annot-submit").disabled, false);
assert.equal(ids(), "1");
await add();
const second = take("POST");
assert.equal(second.body.comment, "edited while pending");
assert.notEqual(second.body.request_id, first.body.request_id);
// Unchanged text closes the draft.
second.resolve(reply(200, { ok: true, annotation: item(2, "edited while pending") }));
await settle();
assert.equal(popOpen(), false);
"#,
        );
    }

    #[test]
    fn unconfirmed_resolve_or_delete_excludes_only_that_item_from_copy() {
        run_annot_scenario(
            r#"
const copied = [];
h.ctx.navigator.clipboard = { writeText: (t) => { copied.push(t); return Promise.resolve(); } };
const one = item(1, "first comment"), two = item(2, "second comment");
await start(one, two);
const copyAll = h.getEl("btn-annot-copy-all");
const rows = () => h.getEl("annot-list").children;
const rowCopy = (li) => li.children[li.children.length - 1].children[0];
async function copyEverything() {
  copied.length = 0;
  copyAll.click();
  h.getEl("btn-annot-copy").click();
  await settle();
  return copied.join("\n");
}
for (const [call, method] of [["resolveAnnotation(1)", "POST"], ["deleteAnnotation(1)", "DELETE"]]) {
  h.eval(call);
  await settle();
  take(method).reject(lost());
  await settle();
  take("GET").reject(lost());
  await settle();
  assert.match(panel(), /Copy excludes #1/);
  assert.equal(rowCopy(rows()[0]).disabled, true, call);
  assert.equal(rowCopy(rows()[1]).disabled, false, call);
  const text = await copyEverything();
  assert.doesNotMatch(text, /first comment/, call);
  assert.match(text, /second comment/, call);
  h.eval(`setAsideTab("annotations")`);
  await settle();
  take("GET").resolve(list(one, two));
  await settle();
  assert.equal(rowCopy(rows()[0]).disabled, false, "confirmed by a newer list");
  assert.match(await copyEverything(), /first comment/);
}
// With nothing else open, Copy All is disabled.
h.eval(`annotItems = [annotItems[0]]; deleteAnnotation(1)`);
await settle();
take("DELETE").reject(lost());
await settle();
assert.equal(copyAll.disabled, true);
assert.equal(h.getEl("btn-annot-copy").disabled, true);
"#,
        );
    }

    #[test]
    fn late_add_reply_cannot_restore_a_deleted_annotation() {
        run_annot_scenario(
            r#"
await start();
async function pendingAdd(comment) {
  draft(comment);
  await add();
  return take("POST");
}
async function reload(...items) {
  h.eval(`setAsideTab("annotations")`);
  await settle();
  take("GET").resolve(list(...items));
  await settle();
}
// 1. Listed, then deleted, before the Add reply; the final reload fails.
let post = await pendingAdd("one");
await reload(item(1, "one"));
h.eval(`deleteAnnotation(1)`);
await settle();
take("DELETE").resolve(reply(200, { ok: true }));
await settle();
take("GET").resolve(list());
await settle();
post.resolve(reply(200, { ok: true, annotation: item(1, "one") }));
await settle();
assert.equal(ids(), "");
assert.match(panel(), /#1 was saved and has since been removed/);
take("GET").reject(lost());
await settle();
assert.equal(ids(), "");

// 2. A list without it was applied while pending: shown, not yet copyable.
h.eval(`closeAnnotPopover()`);
post = await pendingAdd("two");
await reload();
post.resolve(reply(200, { ok: true, annotation: item(2, "two") }));
await settle();
take("GET").reject(lost());
await settle();
assert.equal(ids(), "2");
assert.equal(h.getEl("btn-annot-copy-all").disabled, true);
await reload(item(2, "two"));
assert.equal(h.getEl("btn-annot-copy-all").disabled, false);

// 3. An ordinary Add is copyable at once.
draft("three");
await add();
take("POST").resolve(reply(200, { ok: true, annotation: item(3, "three") }));
await settle();
assert.equal(ids(), "2,3");
assert.equal(h.eval(`isAnnotCopyable(3)`), true);
"#,
        );
    }

    #[test]
    fn exported_box_and_draw_annotations_keep_their_selected_bounds() {
        run_annot_scenario(
            r#"
const view = { class: "android.widget.Button", bounds: [0, 0, 400, 200], clickable: true };
const block = (kind, nodes) => h.eval(`formatAnnotationBlock(${JSON.stringify(
  item(1, "c", { kind, nodes, bounds: [11, 22, 33, 44] }))})`);
for (const kind of ["box", "draw"]) {
  const text = block(kind, [view, view]);
  assert.ok(text.includes("- **Bounds:** `[11,22,33,44]`"), text);
  assert.ok(text.includes("[0,0,400,200]"), text);
  assert.ok(text.includes("Other intersecting views"), text);
}
assert.ok(block("element", []).includes("- **Bounds:** `[11,22,33,44]`"));
assert.ok(!block("element", [view]).includes("**Bounds:**"));
"#,
        );
    }

    #[test]
    fn copied_is_reported_only_when_a_clipboard_write_succeeds() {
        run_page_js_scenario(
            r#"
const h = createHarness();
const button = h.getEl("copy-button");
let textareas = 0;
async function copy() {
  button.textContent = "Copy";
  h.eval(`copyTextToClipboard("t", $("copy-button"), "Copy", "Copied!")`);
  await flushMicrotasks();
  textareas = h.ctx.document.body.children.filter((c) => c.tagName === "TEXTAREA").length;
  return button.textContent;
}
const rejecting = { writeText: () => Promise.reject(new Error("denied")) };
const exec = {
  succeeds: () => true,
  refuses: () => false,
  throws: () => { throw new Error("no"); },
};
for (const clipboard of [undefined, rejecting]) {
  h.ctx.navigator.clipboard = clipboard;
  for (const [name, fn] of Object.entries(exec)) {
    h.ctx.document.execCommand = fn;
    assert.equal(await copy(), name === "succeeds" ? "Copied!" : "Copy failed", name);
    assert.equal(textareas, 0, "the helper textarea is removed");
    h.advanceTimers(1500);
    assert.equal(button.textContent, "Copy");
  }
}
h.ctx.navigator.clipboard = { writeText: () => Promise.resolve() };
assert.equal(await copy(), "Copied!");
"#,
        );
    }

    #[test]
    fn items_not_confirmed_after_a_clear_cannot_be_copied() {
        run_annot_scenario(
            r#"
const copied = [];
h.ctx.navigator.clipboard = { writeText: (t) => { copied.push(t); return Promise.resolve(); } };
const copyAll = h.getEl("btn-annot-copy-all"), copyTool = h.getEl("btn-annot-copy");
const rows = () => h.getEl("annot-list").children;
const rowCopy = (li) => li.children[li.children.length - 1].children[0];
const tags = (li) => li.children[0].children.map((c) => c.textContent);
async function assertCopyable(expected, at) {
  copied.length = 0;
  assert.equal(copyAll.disabled, !expected, at);
  assert.equal(copyTool.disabled, !expected, at);
  assert.ok(rows().length > 0, at);
  for (const li of rows()) {
    const label = rowCopy(li).textContent;
    assert.ok(expected ? (label === "Copy" || label === "Copied!") : label === "Copy", at);
    assert.equal(rowCopy(li).disabled, !expected, at);
    assert.equal(tags(li).includes("unverified"), !expected, at);
  }
  copyAll.click();
  copyTool.click();
  rowCopy(rows()[0]).click();
  await settle();
  assert.equal(copied.length, expected ? 3 : 0, at);
}
const clearReply = reply(200, { ok: true, cleared: 2 });
async function sendClear() {
  h.eval(`clearAnnotations()`);
  await settle();
  return take("POST");
}

// 1. #2 is listed by a GET before the Clear reply; the reload then fails.
await start(item(1, "one"));
await assertCopyable(true, "before Clear");
let clear = await sendClear();
h.eval(`setAsideTab("annotations")`);
await settle();
take("GET").resolve(list(item(1, "one"), item(2, "two")));
await settle();
clear.resolve(clearReply);
await settle();
assert.equal(ids(), "2");
await assertCopyable(false, "reload pending");
take("GET").reject(lost());
await settle();
assert.match(panel(), /could not be refreshed.*Copy is disabled/);
await assertCopyable(false, "reload failed");
// A successful refresh restores what the server kept.
h.eval(`setAsideTab("annotations")`);
await settle();
take("GET").resolve(list(item(2, "two")));
await settle();
await assertCopyable(true, "refreshed");

// 2. Unknown Clear: unverified until a list GET succeeds.
clear = await sendClear();
clear.reject(lost());
await settle();
await assertCopyable(false, "unknown, reload pending");
take("GET").resolve(reply(502, { ok: false }));
await settle();
assert.match(panel(), /Clear outcome unknown.*Copy is disabled/);
await assertCopyable(false, "unknown, reload failed");
h.eval(`setAsideTab("annotations")`);
await settle();
take("GET").resolve(list(item(2, "two")));
await settle();
await assertCopyable(true, "unknown, refreshed");

// 3. An Add that overlapped the Clear replies after a good reload.
h.eval(`annotItems = [${JSON.stringify(item(1, "one"))}]`);
draft("overlap");
await add();
const added = take("POST");
clear = await sendClear();
clear.resolve(clearReply);
await settle();
take("GET").resolve(list(item(9, "kept")));
await settle();
await assertCopyable(true, "post-Clear list");
added.resolve(reply(200, { ok: true, annotation: item(3, "overlap") }));
await settle();
await assertCopyable(false, "overlapping Add reply");
take("GET").reject(lost());
await settle();
await assertCopyable(false, "overlapping Add reply, reload failed");
h.eval(`setAsideTab("annotations")`);
await settle();
take("GET").resolve(list(item(9, "kept")));
await settle();
assert.equal(ids(), "9");
await assertCopyable(true, "overlap refreshed");

// 4. A rejected Clear changes nothing.
clear = await sendClear();
clear.resolve(reply(400, { ok: false, error: "no" }));
await settle();
await assertCopyable(true, "rejected Clear");

// 5. Switching sessions starts verified.
h.eval(`markAnnotListUnverified()`);
await start(item(1, "one"));
await assertCopyable(true, "new session");
"#,
        );
    }

    #[test]
    fn mirror_dom_reconciles_identity_z_order_password_and_activity_change() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({
    session_id: "sess-reconcile",
    guest_gen: 1,
    stream: false,
    watch_only: false,
    can_annotate: true,
    package: "com.example.anim",
    activity: "com.example.anim/.MainActivity",
    display: { w: 1000, h: 2000 },
  });
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
  mirrorMeta = {
    activity: "com.example.anim/.MainActivity",
    package: "com.example.anim",
    display: { w: 1000, h: 2000 },
  };
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "android.widget.FrameLayout",
          bounds: "[0,0][1000,2000]",
          visible: true,
          children: [
            {
              class: "android.widget.Button",
              resource_id: "com.example.anim:id/blink",
              text: "Blink",
              bounds: "[100,200][500,320]",
              visible: true,
              clickable: true,
              children: [],
            },
            {
              class: "android.widget.EditText",
              resource_id: "com.example.anim:id/pass",
              text: "super-secret-123",
              content_desc: "Password",
              password: true,
              bounds: "[100,400][900,520]",
              visible: true,
              clickable: true,
              children: [],
            },
            {
              class: "android.widget.TextView",
              text: "GoneSoon",
              bounds: "[100,600][300,680]",
              visible: true,
              children: [],
            },
          ],
        },
      ],
    },
    "com.example.anim/.MainActivity",
    "com.example.anim",
    { w: 1000, h: 2000 }
  );
  mirrorTreeValid = true;
  renderMirrorDom();
  globalThis._btnRef = mirrorDom.children[1];
  globalThis._passRef = mirrorDom.children[2];
  globalThis._goneRef = mirrorDom.children[3];
  globalThis._btnRef.className += " __paseo-hover";
  globalThis._btnRef.classList.add("__paseo-hover");
`);

assert.equal(h.eval(`mirrorDom.children.length`), 4);
assert.equal(h.eval(`_btnRef.className.startsWith("Button raydo-mirror-node")`), true);
assert.equal(h.eval(`_btnRef.getAttribute("data-testid")`), "com.example.anim:id/blink");
assert.equal(h.eval(`_btnRef.getAttribute("role")`), "button");
assert.equal(h.eval(`_btnRef.textContent`), "");
assert.equal(h.eval(`_passRef.getAttribute("role")`), "textbox");
assert.equal(h.eval(`_passRef.getAttribute("data-text")`), null);
assert.equal(h.eval(`_passRef.getAttribute("aria-label").includes("super-secret")`), false);
assert.equal(h.eval(`_passRef.getAttribute("aria-label").includes("Password")`), true);
assert.equal(
  h.eval(`Number(_goneRef.style.zIndex) > Number(_btnRef.style.zIndex) && Number(_btnRef.style.zIndex) > Number(mirrorDom.children[0].style.zIndex)`),
  true
);

h.eval(`
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "android.widget.FrameLayout",
          bounds: "[0,0][1000,2000]",
          visible: true,
          children: [
            {
              class: "android.widget.Button",
              resource_id: "com.example.anim:id/blink",
              text: "Blinking",
              bounds: "[120,240][520,360]",
              visible: true,
              clickable: true,
              children: [],
            },
            {
              class: "android.widget.EditText",
              resource_id: "com.example.anim:id/pass",
              text: "another-secret",
              content_desc: "Password",
              password: true,
              bounds: "[100,400][900,520]",
              visible: true,
              clickable: true,
              children: [],
            },
          ],
        },
      ],
    },
    "com.example.anim/.MainActivity",
    "com.example.anim",
    { w: 1000, h: 2000 }
  );
  renderMirrorDom();
`);

assert.equal(h.eval(`mirrorDom.children.length`), 3);
assert.equal(h.eval(`mirrorDom.children[1] === _btnRef`), true);
assert.equal(h.eval(`_btnRef.isConnected`), true);
assert.equal(h.eval(`_btnRef.style.left`), "12.0000%");
assert.equal(h.eval(`_btnRef.style.top`), "12.0000%");
assert.equal(h.eval(`_btnRef.getAttribute("data-text")`), "Blinking");
assert.equal(h.eval(`_btnRef.classList.contains("__paseo-hover")`), true);
assert.equal(h.eval(`_goneRef.isConnected`), false);
assert.equal(h.eval(`_passRef.getAttribute("data-text")`), null);

h.eval(`onEvent({ activity: "com.example.anim/.SecondActivity" }, "activity");`);
assert.equal(h.eval(`mirrorDom.children.length`), 0);
assert.equal(h.eval(`_btnRef.isConnected`), false);
"#,
        );
    }

    #[test]
    fn activity_panel_hidden_by_default_persists_and_survives_throwing_storage() {
        run_page_js_scenario(
            r#"
const h = createHarness();
assert.equal(h.getEl("side-panel").hidden, true);
assert.equal(h.getEl("btn-panel").getAttribute("aria-expanded"), "false");
assert.equal(h.getEl("stage").classList.contains("panel-hidden"), true);

h.getEl("btn-panel").click();
assert.equal(h.getEl("side-panel").hidden, false);
assert.equal(h.getEl("btn-panel").getAttribute("aria-expanded"), "true");
assert.equal(h.getEl("stage").classList.contains("panel-hidden"), false);
assert.equal(h.storageMap.get("raydo-view-panel"), "open");

const h2 = createHarness({ storage: { "raydo-view-panel": "open" } });
assert.equal(h2.getEl("side-panel").hidden, false);
assert.equal(h2.getEl("btn-panel").getAttribute("aria-expanded"), "true");
h2.getEl("btn-panel").click();
assert.equal(h2.getEl("side-panel").hidden, true);
assert.equal(h2.storageMap.get("raydo-view-panel"), "closed");

const h3 = createHarness({
  localStorage: {
    getItem() { throw new Error("blocked"); },
    setItem() { throw new Error("blocked"); },
  },
});
assert.equal(h3.getEl("side-panel").hidden, true);
h3.getEl("btn-panel").click();
assert.equal(h3.getEl("side-panel").hidden, false);
assert.equal(h3.getEl("btn-panel").getAttribute("aria-expanded"), "true");
"#,
        );
    }

    #[test]
    fn mirror_boxes_match_what_is_visible() {
        run_page_js_scenario(
            r#"
const h = createHarness();
const node = (cls, bounds, extra) => Object.assign({ class: cls, bounds, visible: true, children: [] }, extra);
const labels = (nodes) => JSON.parse(h.eval(`JSON.stringify(flattenTreeNodes(${JSON.stringify({ nodes })}, ".Main", "p", { w: 1000, h: 2000 }).map((n) => (n.text || n.name || n.class) + " " + n.bounds.join(",")))`));
h.eval(`display = { w: 1000, h: 2000 }`);

const page = node("android.widget.FrameLayout", "[0,0][1000,2000]", {
  window_z: 1,
  children: [
    node("android.view.ViewGroup", "[0,0][600,2000]", { children: [node("android.widget.TextView", "[0,100][600,200]", { text: "Closed menu" })] }),
    node("android.view.ViewGroup", "[0,0][1000,2000]", { children: [
      node("android.widget.TextView", "[0,100][900,200]", { text: "Content" }),
      node("android.widget.Button", "[300,900][700,1000]", { clickable: true, text: "Behind" }),
    ] }),
  ],
});
const dialog = node("android.widget.FrameLayout", "[100,600][900,1400]", {
  window_z: 2,
  children: [
    node("android.view.View", "[200,1190][800,1310]", { clickable: true }),
    node("android.widget.TextView", "[450,1220][550,1280]", { text: "Done" }),
    node("android.widget.Button", "[200,1200][800,1300]", { clickable: true }),
    node("android.widget.ScrollView", "[200,650][800,1100]"),
    node("androidx.compose.ui.viewinterop.ViewFactoryHolder", "[200,650][800,1400]", {
      children: [node("android.widget.TextView", "[200,650][800,1400]", { text: "Long" })],
    }),
  ],
});

const alone = labels([page]);
assert.equal(alone.includes("Content 0,100,900,200"), true);
assert.equal(alone.includes("Behind 300,900,700,1000"), true);
assert.equal(alone.some((l) => l.startsWith("Closed menu")), false);

const both = labels([dialog, page]);
assert.equal(both.some((l) => l.startsWith("Behind")), false);
assert.equal(both.includes("Content 0,100,900,200"), true);
assert.equal(both.includes("Long 200,650,800,1100"), true);
assert.deepEqual(both.filter((l) => l.startsWith("Done")), ["Done 200,1200,800,1300"]);
"#,
        );
    }

    #[test]
    fn mirror_text_boxes_flatten_hit_test_dom_and_annotate() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({
    session_id: "sess-boxes",
    guest_gen: 1,
    stream: false,
    watch_only: false,
    can_annotate: true,
    package: "dev.acos.fixtures.textinput",
    activity: "dev.acos.fixtures.textinput/.LongTextActivity",
    display: { w: 1000, h: 2000 },
  });
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
  mirrorMeta = {
    activity: "dev.acos.fixtures.textinput/.LongTextActivity",
    package: "dev.acos.fixtures.textinput",
    display: { w: 1000, h: 2000 },
  };
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "android.widget.FrameLayout",
          bounds: "[0,0][1000,2000]",
          visible: true,
          children: [
            {
              class: "android.widget.TextView",
              resource_id: "dev.acos.fixtures.textinput:id/long_text",
              text: "Paragraph one two three",
              bounds: "[100,200][900,1000]",
              visible: true,
              clickable: false,
              text_boxes: [
                { kind: "paragraph", bounds: "[120,220][880,400]", text: "Paragraph one" },
                { kind: "paragraph", bounds: "[120,420][880,600]", text: "RTL paragraph" },
                { kind: "paragraph", bounds: "[120,650][120,700]", text: "zero width" },
                { kind: "link", bounds: "[120,300][400,340]", text: "https://example.com/a", url: "https://example.com/a" },
                { kind: "link", bounds: "[410,300][600,340]", text: "Live view docs", url: "https://example.com/live-view" },
              ],
              children: [],
            },
          ],
        },
      ],
    },
    "dev.acos.fixtures.textinput/.LongTextActivity",
    "dev.acos.fixtures.textinput",
    { w: 1000, h: 2000 }
  );
  mirrorTreeValid = true;
  renderMirrorDom();
`);

assert.deepEqual(
  JSON.parse(h.eval(`JSON.stringify(mirrorNodes.map((n) => n.kind || ""))`)),
  ["", "", "paragraph", "paragraph", "link", "link"]
);
assert.equal(h.eval(`mirrorNodes[2].depth`), 2);
assert.equal(h.eval(`mirrorNodes[2].clickable`), false);
assert.equal(h.eval(`mirrorNodes[2].key.endsWith("/~paragraph/0")`), true);
assert.equal(h.eval(`mirrorNodes[3].key.endsWith("/~paragraph/1")`), true);
assert.equal(h.eval(`mirrorNodes[4].depth`), 3);
assert.equal(h.eval(`mirrorNodes[4].clickable`), true);
assert.equal(h.eval(`mirrorNodes[4].key.endsWith("/~link/0")`), true);
assert.equal(h.eval(`mirrorNodes[4].url`), "https://example.com/a");
assert.equal(h.eval(`mirrorNodes[5].url`), "https://example.com/live-view");
assert.deepEqual(JSON.parse(h.eval(`JSON.stringify(mirrorNodes[4].bounds)`)), [120, 300, 400, 340]);

const linkHit = JSON.parse(h.eval(`JSON.stringify(findDeepestNodeAt({ x: 200, y: 320 }))`));
assert.equal(linkHit.kind, "link");
assert.equal(linkHit.url, "https://example.com/a");
assert.equal(linkHit.clickable, true);

const paragraphHit = JSON.parse(h.eval(`JSON.stringify(findDeepestNodeAt({ x: 700, y: 450 }))`));
assert.equal(paragraphHit.kind, "paragraph");
assert.equal(paragraphHit.text, "RTL paragraph");
assert.equal(paragraphHit.url, undefined);

const parentHit = JSON.parse(h.eval(`JSON.stringify(findDeepestNodeAt({ x: 300, y: 800 }))`));
assert.equal(parentHit.class, "android.widget.TextView");
assert.equal(parentHit.kind, undefined);
assert.equal(h.eval(`findDeepestNodeAt({ x: -1, y: -1 })`) === null, true);

const snap = JSON.parse(h.eval(`JSON.stringify(snapshotNode(findDeepestNodeAt({ x: 200, y: 320 })))`));
assert.equal(snap.kind, "link");
assert.equal(snap.url, "https://example.com/a");
assert.match(h.eval(`formatNodeSummary(findDeepestNodeAt({ x: 200, y: 320 }))`), /https:\/\/example\.com\/a/);
assert.match(h.eval(`formatMirrorAriaLabel(findDeepestNodeAt({ x: 200, y: 320 }))`), /https:\/\/example\.com\/a/);

assert.equal(h.eval(`mirrorDom.children.length`), 6);
assert.equal(h.eval(`mirrorDom.children[2].attrs.get("role")`), "paragraph");
assert.equal(h.eval(`mirrorDom.children[2].attrs.get("data-kind")`), "paragraph");
assert.equal(h.eval(`mirrorDom.children[4].attrs.get("role")`), "link");
assert.equal(h.eval(`mirrorDom.children[4].attrs.get("data-kind")`), "link");
assert.equal(h.eval(`mirrorDom.children[4].attrs.get("data-url")`), "https://example.com/a");
assert.equal(h.eval(`mirrorDom.children[4].attrs.get("data-clickable")`), "true");
assert.equal(h.eval(`mirrorDom.children[4].attrs.get("aria-label").includes("https://example.com/a")`), true);
assert.equal(
  h.eval(`Number(mirrorDom.children[4].style.zIndex) > Number(mirrorDom.children[2].style.zIndex) && Number(mirrorDom.children[2].style.zIndex) > Number(mirrorDom.children[1].style.zIndex)`),
  true
);

h.eval(`
  setAnnotMode(true);
  handleAnnotPointerDown({ pointerId: 1, clientX: 0, clientY: 0, preventDefault() {} }, { x: 200, y: 320 });
`);
assert.equal(h.eval(`annotPending.kind`), "element");
assert.equal(h.eval(`annotPending.nodes.length`), 1);
assert.equal(h.eval(`annotPending.nodes[0].kind`), "link");
assert.equal(h.eval(`annotPending.nodes[0].url`), "https://example.com/a");
assert.deepEqual(JSON.parse(h.eval(`JSON.stringify(annotPending.bounds)`)), [120, 300, 400, 340]);

h.eval(`
  closeAnnotPopover();
  handleAnnotPointerDown({ pointerId: 2, clientX: 0, clientY: 0, preventDefault() {} }, { x: 300, y: 800 });
`);
assert.equal(h.eval(`annotPending.nodes[0].class`), "android.widget.TextView");
assert.equal(h.eval(`annotPending.nodes[0].kind`), undefined);

const caps = h.eval(`
  (() => {
    const many = [];
    for (let i = 0; i < 70; i++) many.push({ kind: "paragraph", bounds: "[10,10][20,20]", text: "p" + i });
    for (let i = 0; i < 70; i++) many.push({ kind: "link", bounds: "[10,10][20,20]", text: "l" + i, url: "https://example.com/" + i });
    const nodes = flattenTreeNodes(
      { nodes: [{ class: "android.widget.TextView", bounds: "[0,0][100,100]", text: "many", visible: true, text_boxes: many, children: [] }] },
      ".Main",
      "p",
      { w: 1000, h: 2000 }
    );
    return {
      paragraphs: nodes.filter((n) => n.kind === "paragraph").length,
      links: nodes.filter((n) => n.kind === "link").length,
    };
  })()
`);
assert.equal(caps.paragraphs, 64);
assert.equal(caps.links, 64);

const hidden = h.eval(`
  flattenTreeNodes(
    {
      nodes: [{
        class: "android.widget.EditText",
        resource_id: "p:id/pass",
        text: "secret",
        password: true,
        bounds: "[0,0][500,100]",
        visible: true,
        text_boxes: [{ kind: "paragraph", bounds: "[0,0][500,100]", text: "secret" }],
        children: [],
      }],
    },
    ".Main",
    "p",
    { w: 1000, h: 2000 }
  ).filter((n) => n.kind || n.text).length
`);
assert.equal(hidden, 0);
"#,
        );
    }

    #[test]
    fn hashchange_opens_the_named_session_and_closes_on_empty_hash() {
        run_page_js_scenario(
            r##"
const sessA = { session_id: "sess-a", guest_gen: 1, stream: false, watch_only: false, display: { w: 1000, h: 2000 } };
const sessB = { session_id: "sess-b", guest_gen: 1, stream: false, watch_only: false, display: { w: 1000, h: 2000 } };
const h = createHarness({
  fetch: async () => ({ ok: true, status: 200, json: async () => ({ sessions: [sessA, sessB] }) }),
});
for (let i = 0; i < 8; i++) await flushMicrotasks();
assert.equal(h.eval(`current`), null);
h.eval(`location.hash = "#s=sess-b"`);
h.dispatchWindow("hashchange");
assert.equal(h.eval(`current && current.session_id`), "sess-b");
h.eval(`location.hash = "#s=sess-a"`);
h.dispatchWindow("hashchange");
assert.equal(h.eval(`current && current.session_id`), "sess-a");
h.eval(`location.hash = ""`);
h.dispatchWindow("hashchange");
assert.equal(h.eval(`current`), null);
h.eval(`location.hash = "#s=sess-b"`);
h.dispatchWindow("hashchange");
assert.equal(h.eval(`current && current.session_id`), "sess-b");
"##,
        );
    }

    #[test]
    fn mirror_dom_exposes_react_test_id_and_annotate_reports_it() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  openSession({
    session_id: "sess-rn",
    guest_gen: 1,
    stream: false,
    watch_only: false,
    can_annotate: true,
    package: "dev.acos.fixtures.rnhello",
    activity: "dev.acos.fixtures.rnhello/.MainActivity",
    display: { w: 1000, h: 2000 },
  });
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  display = { w: 1000, h: 2000 };
  mirrorMeta = {
    activity: "dev.acos.fixtures.rnhello/.MainActivity",
    package: "dev.acos.fixtures.rnhello",
    display: { w: 1000, h: 2000 },
  };
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "android.view.ViewGroup",
          bounds: "[0,0][1000,2000]",
          visible: true,
          children: [
            {
              class: "android.widget.Button",
              test_id: "hello-button",
              text: "Increment",
              bounds: "[100,200][900,400]",
              visible: true,
              clickable: true,
              children: [],
            },
            {
              class: "android.widget.TextView",
              resource_id: "pkg:id/plain",
              test_id: "count-text",
              text: "count: 0",
              bounds: "[100,500][900,700]",
              visible: true,
              children: [],
            },
            {
              class: "android.widget.TextView",
              resource_id: "pkg:id/only_id",
              text: "id only",
              bounds: "[100,800][900,900]",
              visible: true,
              children: [],
            },
          ],
        },
      ],
    },
    "dev.acos.fixtures.rnhello/.MainActivity",
    "dev.acos.fixtures.rnhello",
    { w: 1000, h: 2000 }
  );
  mirrorTreeValid = true;
  renderMirrorDom();
`);
assert.equal(h.eval(`mirrorDom.children[1].getAttribute("data-testid")`), "hello-button");
assert.equal(h.eval(`mirrorDom.children[2].getAttribute("data-testid")`), "count-text");
assert.equal(h.eval(`mirrorDom.children[2].getAttribute("data-resource-id")`), "pkg:id/plain");
assert.equal(h.eval(`mirrorDom.children[3].getAttribute("data-testid")`), "pkg:id/only_id");
const button = JSON.parse(h.eval(`JSON.stringify(findDeepestNodeAt({ x: 200, y: 300 }))`));
assert.equal(button.test_id, "hello-button");
assert.match(h.eval(`formatNodeSummary(findDeepestNodeAt({ x: 200, y: 300 }))`), /testid=hello-button/);
assert.match(h.eval(`formatMirrorAriaLabel(findDeepestNodeAt({ x: 200, y: 300 }))`), /testid: hello-button/);
const snap = JSON.parse(h.eval(`JSON.stringify(snapshotNode(findDeepestNodeAt({ x: 200, y: 300 })))`));
assert.equal(snap.test_id, "hello-button");
h.eval(`
  setAnnotMode(true);
  handleAnnotPointerDown({ pointerId: 1, clientX: 0, clientY: 0, preventDefault() {} }, { x: 200, y: 300 });
`);
assert.equal(h.eval(`annotPending.nodes[0].test_id`), "hello-button");
assert.match(h.eval(`formatNodeSummary(annotPending.nodes[0])`), /testid=hello-button/);
"#,
        );
    }

    #[test]
    fn annotate_pick_inherits_nearest_test_id_from_an_ancestor() {
        run_page_js_scenario(
            r#"
const h = createHarness();
h.eval(`
  display = { w: 1000, h: 2000 };
  mirrorMeta = { activity: ".Main", package: "dev.acos.fixtures.rnhello", display: { w: 1000, h: 2000 } };
  mirrorNodes = flattenTreeNodes(
    {
      nodes: [
        {
          class: "com.facebook.react.views.view.ReactViewGroup",
          test_id: "hello-button",
          content_desc: "TAP ME",
          bounds: "[100,100][900,500]",
          visible: true,
          clickable: true,
          children: [
            {
              class: "com.facebook.react.views.text.ReactTextView",
              text: "TAP ME",
              bounds: "[150,200][850,400]",
              visible: true,
              children: [],
            },
          ],
        },
      ],
    },
    ".Main",
    "dev.acos.fixtures.rnhello",
    { w: 1000, h: 2000 }
  );
  mirrorTreeValid = true;
  renderMirrorDom();
`);
assert.equal(h.eval(`mirrorDom.children[0].getAttribute("data-testid")`), "hello-button");
const child = JSON.parse(h.eval(`JSON.stringify(findDeepestNodeAt({ x: 500, y: 300 }))`));
assert.equal(child.class, "com.facebook.react.views.text.ReactTextView");
assert.equal(child.test_id, "");
assert.equal(child.annot_test_id, "hello-button");
const snap = JSON.parse(h.eval(`JSON.stringify(snapshotNode(findDeepestNodeAt({ x: 500, y: 300 })))`));
assert.equal(snap.test_id, "hello-button");
h.eval(`
  setAnnotMode(true);
  handleAnnotPointerDown({ pointerId: 1, clientX: 0, clientY: 0, preventDefault() {} }, { x: 500, y: 300 });
`);
assert.equal(h.eval(`annotPending.nodes[0].test_id`), "hello-button");
assert.match(h.eval(`formatNodeSummary(annotPending.nodes[0])`), /testid=hello-button/);
"#,
        );
    }

    #[test]
    fn watch_only_verify_with_has_tree_fetches_readonly_boxes_and_host_picker_blocks_leftover_events() {
        run_page_js_scenario(
            r#"
const urls = [];
const verifySess = {
  session_id: "verify-1",
  guest_gen: 1,
  stream: false,
  watch_only: true,
  can_annotate: false,
  has_tree: true,
  package: "com.example.v",
  activity: ".Main",
  display: { w: 1000, h: 2000 },
};
const h = createHarness({
  fetch: async (url) => {
    const u = String(url);
    urls.push(u);
    if (u.includes("/api/tree/")) {
      return {
        ok: true,
        status: 200,
        json: async () => ({
          ok: true,
          activity: ".Main",
          package: "com.example.v",
          display: { w: 1000, h: 2000 },
          tree: {
            nodes: [
              { class: "android.widget.Button", text: "VerifyBtn", bounds: "[10,10][200,100]", visible: true, clickable: true, children: [] },
            ],
          },
        }),
      };
    }
    return { ok: true, status: 200, json: async () => ({ sessions: [verifySess] }) };
  },
});
await flushMicrotasks();
urls.length = 0;

h.eval(`
  openSession(${JSON.stringify(verifySess)});
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
`);
h.advanceTimers(200);
await flushMicrotasks();
assert.equal(urls.some((u) => u.includes("/api/tree/verify-1")), true);
assert.equal(urls.some((u) => u.includes("/api/annotations/")), false);
assert.equal(h.getEl("btn-annotate").disabled, true);
assert.equal(h.getEl("mirror-dom").children.length, 1);

const h2 = createHarness();
h2.eval(`
  openSession({
    session_id: "sess-input",
    guest_gen: 1,
    stream: false,
    watch_only: false,
    can_annotate: true,
    display: { w: 1000, h: 2000 },
  });
  frame.width = 1000;
  frame.height = 2000;
  frameSize = { w: 1000, h: 2000 };
  screenWrap.dispatchEvent({ type: "pointerup", pointerId: 77, clientX: 50, clientY: 50 });
`);
assert.equal(h2.createdSockets.length, 0);

h2.dispatchDocument("keydown", { key: "a", defaultPrevented: true });
h2.eval(`document.documentElement.classList.add("__paseo-select-mode")`);
h2.dispatchDocument("keydown", { key: "Escape" });
h2.eval(`document.documentElement.classList.remove("__paseo-select-mode")`);
h2.eval(`document.activeElement = { tagName: "DIV", shadowRoot: { activeElement: { tagName: "TEXTAREA" } } }`);
h2.dispatchDocument("keydown", { key: "x" });
h2.eval(`document.activeElement = null; document.querySelector = (q) => q === "[data-t3code-annotation-ui]" ? {} : null`);
h2.dispatchDocument("keydown", { key: "y" });
h2.eval(`document.querySelector = () => null; document.activeElement = { tagName: "DIV", getRootNode: () => document }`);
h2.dispatchDocument("keydown", { key: "z" });
assert.equal(h2.createdSockets.length, 0);
"#,
        );
    }
}
