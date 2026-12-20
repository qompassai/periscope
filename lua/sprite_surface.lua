-- sprite_surface.lua — thin nvim bridge for the sprite-surface driver.
--
-- The driver (Rust, `sprite-surface play`) owns the terminal protocol:
-- the filmstrip is transmitted ONCE under an image NUMBER (kitty's
-- `I=` key; the terminal assigns the real id); animation and travel
-- are placement-only re-places of a source rectangle. The bridge owns
-- only the layout anchor — a borderless, text-empty floating window —
-- and reports its screen rectangle to the driver. The cursor is never
-- an input to placement.
--
-- Capabilities are PROBED, not inferred from the terminal's name
-- (docs-fix batch, register M2): at start the bridge sends the kitty
-- support query + `e=` feature queries + a mode-2026 DECRQM through
-- nvim_ui_send, collects the TermResponse replies, writes a caps file
-- and passes it to the driver (--caps). The same TermResponse handler
-- stays registered for the session: an ENOENT reply is the terminal's
-- eviction signal and is forwarded to the driver as `retransmit`; the
-- id-assignment reply is forwarded as `imageid <id>`. FocusGained and
-- VimResized also send `reanchor` (focus/alt-screen transitions can
-- clear placements; a re-place is the cure).
--
-- Stills: `:SpriteSurfaceStill <png>` displays a single image through
-- vim.ui.img (ADOPTED scoped, spike 2026-12-19: gate numbers meet or
-- beat the driver baseline on kitty + ghostty) wherever
-- vim.ui.img._supported() is true. vim.ui.img has no source-rectangle
-- placement, so the filmstrip stays on the driver; _supported() is a
-- blocking probe and is called ONCE, cached, never per tick.
--
-- Anchor: float only in this build. The unicode-placeholder strategy
-- was first evaluated head-to-head and NOT ADAPTED -- a verdict the
-- 2026-12-19 retest REVERSED: placeholders render pixel-exact on
-- kitty 0.51.1 (bare and in nvim) once the float's winblend=100 is
-- removed (winblend blends the id-carrying colours away). The mode is
-- not implemented here; asking for it refuses by name as a scope
-- boundary. See RETEST-PLACEHOLDER.md and the surface RECORD addendum.
--
-- Load on demand only; NOT wired into config startup.
--
-- Vendored into periscope (2026-12-19, the sprite-surface fold):
-- this file is Periscope tool payload. The broker's sprite family
-- (sprite_probe / sprite_show / sprite_state / sprite_stop) loads it
-- on demand through nvim_exec_lua; it is never written into the
-- user's diver config. Hand loading still works exactly as before:
--   :luafile <periscope repo>/lua/sprite_surface.lua
--   :SpriteSurfaceStart
--   :SpriteSurfaceStop
--   :SpriteSurfaceState
--
-- Fold adaptations are marked inline where they land: M.start and
-- M.still return outcome tables for the broker, M.probe and
-- M.state_table expose the probe and the session state as data, and
-- the module registers itself in _G.__periscope_sprite_surface so a
-- broker load and a hand load share one state table.
--
-- Env: SPRITE_SURFACE_BIN, SPRITE_SURFACE_SPEC, SPRITE_SURFACE_LOG.

local M = {}
local uv = vim.uv
local ffi = require("ffi")
ffi.cdef([[
int open(const char *path, int flags, ...);
int close(int fd);
int ioctl(int fd, unsigned long request, ...);
struct sprsurf_winsize { unsigned short ws_row, ws_col, ws_xpixel, ws_ypixel; };
]])

-- Fold adaptation: the fallbacks point at the periscope tree (the
-- walk spec is the repo's test fixture now). The broker always sets
-- SPRITE_SURFACE_BIN explicitly before loading this file; the SPEC
-- fallback only serves hand use.
local BIN = vim.env.SPRITE_SURFACE_BIN
  or (vim.env.HOME .. "/.GH/Qompass/periscope/target/release/sprite-surface")
local SPEC = vim.env.SPRITE_SURFACE_SPEC
  or (vim.env.HOME .. "/.GH/Qompass/periscope/tests/fixtures/sprite-surface/walk.sprite-clip.json")
local LOG = vim.env.SPRITE_SURFACE_LOG or "/tmp/sprite-surface-driver.log"

local SPR_PX_W, SPR_PX_H = 280, 356
local CORRIDOR_COLS = 40
-- one strip, one image NUMBER (77, the spec's image_number): clips are
-- frame ranges inside the strip, not separate images.

local S = {
  job = nil, chan = nil, win = nil, buf = nil, mode = nil,
  sock = nil, watch_timer = nil,
  last_anchor = nil, travel_tick = 0, sprite_cols = 0, sprite_rows = 0,
}

local function notify(msg)
  vim.notify("[sprite-surface] " .. msg, vim.log.levels.INFO)
end

local function frontend_refusal()
  if vim.g.neovide then
    return "REFUSED frontend=neovide: Neovide does not implement the kitty "
      .. "graphics protocol (no image placements, no unicode placeholders); "
      .. "the surface cannot display here. Editor left untouched."
  end
  local tp = vim.env.TERM_PROGRAM or ""
  local term = vim.env.TERM or ""
  if tp == "kitty" or tp == "ghostty" or term:find("kitty") or term:find("ghostty") then
    return nil
  end
  return string.format(
    "REFUSED frontend: TERM_PROGRAM=%q TERM=%q — the surface targets kitty-graphics terminals (kitty, ghostty).",
    tp, term)
end

local function tty_path()
  return uv.fs_readlink("/proc/self/fd/1")
end

local function cell_geometry()
  local fd = ffi.C.open(tty_path(), 2)
  assert(fd >= 0, "cannot open pty")
  local ws = ffi.new("struct sprsurf_winsize")
  local rc = ffi.C.ioctl(fd, 0x5413, ws)
  ffi.C.close(fd)
  assert(rc == 0, "TIOCGWINSZ failed")
  return {
    cell_w = tonumber(ws.ws_xpixel) / tonumber(ws.ws_col),
    cell_h = tonumber(ws.ws_ypixel) / tonumber(ws.ws_row),
  }
end

local function send(line)
  if not S.chan then return end
  pcall(vim.fn.chansend, S.chan, line .. "\n")
end

local function float_rect()
  if not (S.win and vim.api.nvim_win_is_valid(S.win)) then return nil end
  local pos = vim.api.nvim_win_get_position(S.win) -- 0-based [row, col]
  return { row = pos[1] + 1, col = pos[2] + 1 }
end

local function push_anchor()
  local rect = float_rect()
  if not rect then return end
  local key = string.format("%d,%d,%d,%d", rect.row, rect.col, S.sprite_rows, S.sprite_cols)
  if key == S.last_anchor then return end
  -- The driver now starts AFTER the caps probe (~500 ms), so the
  -- watch timer can fire before the socket exists. The dedupe key
  -- must only be consumed by a send that actually went out, or the
  -- first real anchor is swallowed as a "duplicate" (gate finding,
  -- docs-fix kitty run 1: TRANSMITTED but zero placements).
  if not S.chan then return end
  S.last_anchor = key
  send(string.format("anchor %d %d %d %d", rect.row, rect.col, S.sprite_rows, S.sprite_cols))
  local f = io.open(LOG, "a")
  if f then
    f:write(string.format("ANCHORGRID lines=%d cols=%d row=%d col=%d srows=%d scols=%d\n",
      vim.o.lines, vim.o.columns, rect.row, rect.col, S.sprite_rows, S.sprite_cols))
    f:close()
  end
end

-- The float's config row/col are computed at creation; when the grid is
-- resized the float does NOT follow on its own (gate finding, kitty run 1:
-- a window that grew after creation left the float at row 1). Reposition
-- it from the live grid, then re-anchor.
local function reposition_float()
  if not (S.win and vim.api.nvim_win_is_valid(S.win)) then return end
  local cfg = vim.api.nvim_win_get_config(S.win)
  cfg.row = vim.o.lines - S.sprite_rows - 3
  cfg.col = vim.o.columns - CORRIDOR_COLS - 1
  vim.api.nvim_win_set_config(S.win, cfg)
end

-- ---- capability probing + protocol replies (register M2/M5/M6) ----

local CAPS_FILE = string.format("/tmp/sprsurf-%d.caps", vim.fn.getpid())
local caps_state = { replies = {}, done = false, supported_cache = nil, last_caps = nil }

local function caps_parse(replies)
  local text = table.concat(replies, "")
  local caps = {
    graphics = false, placeholders = false, cursor_policy = false,
    anim_load = false, anim_control = false, anim_compose = false,
    sync2026 = false,
  }
  local function has_reply_with(...)
    for _, r in ipairs(replies) do
      local ok = true
      for _, needle in ipairs({ ... }) do
        if not r:find(needle, 1, true) then ok = false break end
      end
      if ok then return true end
    end
    return false
  end
  if text:find("_G", 1, true) then caps.graphics = true end
  if has_reply_with("e=T", "U=1") then caps.placeholders = true end
  if has_reply_with("e=T", "C=1") then caps.cursor_policy = true end
  if has_reply_with("e=f") then caps.anim_load = true end
  if has_reply_with("e=a") then caps.anim_control = true end
  if has_reply_with("e=c") then caps.anim_compose = true end
  if text:find("?2026;1$y", 1, true) or text:find("?2026;2$y", 1, true) then
    caps.sync2026 = true
  end
  return caps
end

local function caps_line(c)
  local b = function(x) return x and "true" or "false" end
  return string.format(
    "caps graphics=%s placeholders=%s cursor_policy=%s anim_load=%s anim_control=%s anim_compose=%s sync2026=%s",
    b(c.graphics), b(c.placeholders), b(c.cursor_policy), b(c.anim_load),
    b(c.anim_control), b(c.anim_compose), b(c.sync2026))
end

-- Session-long reply handler: eviction + assignment forwarding.
local function on_term_response(ev)
  local seq = ""
  if type(ev) == "table" and ev.data then
    seq = ev.data.sequence or ev.data or ""
  end
  if type(seq) ~= "string" then seq = tostring(seq) end
  if not caps_state.done then
    caps_state.replies[#caps_state.replies + 1] = seq
  end
  if seq:find("ENOENT", 1, true) then
    send("retransmit")
  end
  local assigned = seq:match("_Gi=(%d+),I=77;OK")
  if assigned then send("imageid " .. assigned) end
end

--- Probe capabilities once, then call cb(capsfile_or_nil).
local function collect_caps(cb)
  if vim.env.NVIM then
    -- nested :terminal: the outer instance intercepts APCs (TermRequest
    -- relay findings, REDERIVE-NESTED 2026-12-19); probing would burn
    -- the full timeout and learn nothing. The driver env-guesses.
    cb(nil)
    return
  end
  caps_state.replies, caps_state.done = {}, false
  local grp = vim.api.nvim_create_augroup("SpriteSurfaceProbe", { clear = true })
  local ok_ev = pcall(vim.api.nvim_create_autocmd, "TermResponse", {
    group = grp,
    callback = on_term_response,
  })
  if not ok_ev then
    cb(nil) -- no TermResponse on this build: env-guess fallback
    return
  end
  local burst = "\27_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\27\\"
    .. "\27_Ga=q,i=32,e=T,U=1,C=1\27\\"
    .. "\27_Ga=q,i=33,e=f\27\\"
    .. "\27_Ga=q,i=34,e=a\27\\"
    .. "\27_Ga=q,i=35,e=c\27\\"
    .. "\27[?2026$p"
    .. "\27[c"
  pcall(vim.api.nvim_ui_send, burst)
  vim.defer_fn(function()
    caps_state.done = true
    if #caps_state.replies == 0 then
      -- Fold adaptation: a completed probe with zero replies is a
      -- measured all-false matrix (the terminal answered nothing),
      -- distinct from a probe that could not run at all.
      caps_state.last_caps = caps_parse({})
      local f = io.open(LOG, "a")
      if f then f:write("CAPS no TermResponse replies; driver falls back to env guess\n") f:close() end
      cb(nil)
      return
    end
    local parsed = caps_parse(caps_state.replies)
    caps_state.last_caps = parsed
    local line = caps_line(parsed)
    local f = io.open(CAPS_FILE, "w")
    if f then f:write(line .. "\n") f:close() end
    local lf = io.open(LOG, "a")
    if lf then lf:write("CAPS " .. line .. "\n") lf:close() end
    cb(CAPS_FILE)
  end, 500)
end

--- Fold adaptation: the broker's sprite_probe. Runs the same caps
--- probe collect_caps performs at start and returns the measured
--- capability matrix as data. `probed` is false when no probe could
--- run (nested terminal, no TermResponse on this build): the matrix
--- is then all-false and must be read as unmeasured, not incapable.
function M.probe()
  caps_state.last_caps = nil
  local done = false
  collect_caps(function() done = true end)
  vim.wait(3000, function() return done end, 25)
  local caps = caps_state.last_caps
  if caps == nil then
    return {
      graphics = false, placeholders = false, cursor_policy = false,
      anim_load = false, anim_control = false, anim_compose = false,
      sync2026 = false, probed = false,
    }
  end
  local out = {}
  for key, value in pairs(caps) do out[key] = value end
  out.probed = true
  return out
end

-- ---- vim.ui.img stills (scoped adoption; see header) ----

local still = { id = nil }

--- vim.ui.img._supported() is BLOCKING (up to its timeout; ~1.6 s in a
--- nested :terminal where the query is never answered). Call once,
--- cache forever, never per tick. Skipped entirely when nested.
local function ui_img_supported()
  if caps_state.supported_cache ~= nil then return caps_state.supported_cache end
  if vim.env.NVIM then
    caps_state.supported_cache = false
    return false
  end
  local ok, sup = pcall(vim.ui.img._supported, { timeout = 600 })
  caps_state.supported_cache = (ok and sup) and true or false
  return caps_state.supported_cache
end

--- Display one still PNG through vim.ui.img at the float anchor.
--- Fold adaptation: returns a refusal table when refused, the
--- session state table when displayed (the user command ignores
--- the return; the broker's sprite_show answers with it).
function M.still(path, row, col, cols, rows)
  if not ui_img_supported() then
    local msg = "REFUSED still: vim.ui.img._supported() is false here; the driver path is the fallback"
    notify(msg)
    return { refused = true, name = "sprite_still_refused", message = msg }
  end
  M.still_stop()
  local data = vim.fn.readblob(path)
  still.id = vim.ui.img.set(data, {
    row = row or (vim.o.lines - 20), col = col or (vim.o.columns - 30),
    width = cols or 28, height = rows or 18, zindex = 50,
  })
  notify("still displayed id=" .. tostring(still.id))
  return M.state_table()
end

function M.still_stop()
  if still.id then
    pcall(vim.ui.img.del, still.id)
    still.id = nil
  end
end

-- ---- lifecycle ----

--- Fold adaptation: start takes an optional spec path (the
--- broker's sprite_show names one per call) and reports its outcome
--- as data — a refusal table, or nil while the start is still
--- pending (geometry retries, the caps probe), with the terminal
--- outcome readable from M.outcome() once it lands. Hand callers
--- (the user commands) ignore the returns, as before.
--- Fold adaptation: the synchronous decisions of M.start, shared
--- with the broker's sprite_show. Already-running, the frontend
--- refusal, the placeholder scope refusal, and the unknown-mode
--- refusal are all decidable without the asynchronous settle
--- (geometry retries, the caps probe, the socket wait), so the
--- broker answers them by name before it schedules the start.
--- Returns a refusal table, or nil when the start may proceed.
--- Side effects are M.start's own: the notification, the log
--- lines, and the outcome slot for the refusals that carry one.
function M.precheck(mode)
  mode = mode or "float"
  if S.job then
    local msg = "already running (mode=" .. tostring(S.mode) .. "); :SpriteSurfaceStop first"
    notify(msg)
    return { refused = true, name = "sprite_already_running", message = msg }
  end
  S.outcome = nil
  local refusal = frontend_refusal()
  if refusal then
    notify(refusal)
    local f = io.open(LOG, "a")
    if f then f:write(refusal .. "\n") f:close() end
    S.outcome = { refused = true, name = "sprite_frontend_refused", message = refusal }
    return S.outcome
  end
  if mode == "placeholder" then
    -- CORRECTED 2026-12-19 (register M11 retest): the original
    -- NOT ADAPTED verdict was WRONG. Placeholders render pixel-exact
    -- on kitty 0.51.1, bare and inside nvim; the fatal error in both
    -- original attempts was the float's winblend=100, which makes
    -- nvim emit the placeholder cells with blended colours so the
    -- encoded image/placement ids never reach the terminal at value.
    -- The mode is still not implemented in this build (the float
    -- anchor is what ships); this refusal is a scope boundary, not a
    -- capability verdict, and a placeholder-anchor build is a
    -- separate commission. See RETEST-PLACEHOLDER.md.
    local msg = "REFUSED placeholder anchor: not implemented in this build "
      .. "(float anchor ships). Placeholders DO render on kitty 0.51.1 "
      .. "per the 2026-12-19 retest -- the original rejection was a "
      .. "winblend=100 defect in our float, now corrected in the record."
    notify(msg)
    local f = io.open(LOG, "a")
    if f then f:write("REFUSED placeholder mode (not implemented in this build; retest 2026-12-19: renders with the winblend correction)\n") f:close() end
    S.outcome = { refused = true, name = "sprite_placeholder_not_implemented", message = msg }
    return S.outcome
  end
  if mode ~= "float" then
    local msg = "unknown mode " .. mode .. " (want float)"
    notify(msg)
    S.outcome = { refused = true, name = "sprite_unknown_mode", message = msg }
    return S.outcome
  end
  return nil
end

function M.start(mode, spec)
  mode = mode or "float"
  local pre = M.precheck(mode)
  if pre then return pre end
  S.outcome = nil
  local spec_path = spec or SPEC
  -- tty pixel geometry is UNTRUSTED (diagnosis v3.1 req 4): a freshly
  -- spawned terminal reports 0 pixel height until the compositor
  -- configures its output, and a non-terminal front-end reports 0x0
  -- forever. Wait for sane geometry (bounded); if it never becomes
  -- sane, refuse by name - never divide by it, never place from it.
  local ok, geo = pcall(cell_geometry)
  if not ok or geo.cell_h <= 0 or geo.cell_w <= 0 or vim.o.lines < 4 then
    S.geo_retries = (S.geo_retries or 0) + 1
    if S.geo_retries <= 24 then
      vim.defer_fn(function() M.start(mode, spec) end, 125)
      return
    end
    S.geo_retries = 0
    local msg = "REFUSED tty geometry unusable (0-pixel signature) after 3s - "
      .. "this front-end has no graphics geometry; abstaining"
    notify(msg)
    local f = io.open(LOG, "a")
    if f then f:write("REFUSED zero-geometry front-end\n") f:close() end
    S.outcome = { refused = true, name = "sprite_geometry_refused", message = msg }
    return S.outcome
  end
  S.sprite_cols = math.ceil(SPR_PX_W / geo.cell_w)
  S.sprite_rows = math.ceil(SPR_PX_H / geo.cell_h)
  -- degenerate geometry: the sprite must fit the grid with margin.
  -- A float computed off a too-small grid anchors at negative rows and
  -- places garbage (gate finding, 17-line window); abstain by name.
  -- The fit check shares the geometry retry budget: a terminal still
  -- being resized into its final shape (ghostty in a nested
  -- compositor) crosses the threshold a second later, while a
  -- genuinely small window refuses after the same bounded wait.
  if vim.o.lines < S.sprite_rows + 4 or vim.o.columns < CORRIDOR_COLS + 2 then
    S.geo_retries = (S.geo_retries or 0) + 1
    if S.geo_retries <= 24 then
      vim.defer_fn(function() M.start(mode, spec) end, 125)
      return
    end
    S.geo_retries = 0
    local msg = string.format(
      "REFUSED grid %dx%d too small for a %d-row sprite (need >= %d lines)",
      vim.o.columns, vim.o.lines, S.sprite_rows, S.sprite_rows + 4)
    notify(msg)
    local f = io.open(LOG, "a")
    if f then
      f:write(string.format("REFUSED degenerate grid cols=%d lines=%d sprite_rows=%d cell=%.1fx%.1f\n",
        vim.o.columns, vim.o.lines, S.sprite_rows, geo.cell_w, geo.cell_h))
      f:close()
    end
    S.outcome = { refused = true, name = "sprite_grid_too_small", message = msg }
    return S.outcome
  end
  S.mode = mode
  S.sock = string.format("/tmp/sprsurf-%d.sock", vim.fn.getpid())

  S.buf = vim.api.nvim_create_buf(false, true)
  vim.bo[S.buf].bufhidden = "wipe"
  local width = CORRIDOR_COLS
  local height = S.sprite_rows
  S.win = vim.api.nvim_open_win(S.buf, false, {
    relative = "editor",
    width = width,
    height = height,
    row = vim.o.lines - height - 3,
    col = vim.o.columns - width - 1,
    style = "minimal",
    border = "none",
    focusable = false,
    zindex = 60,
  })
  vim.wo[S.win].winblend = 100
  vim.wo[S.win].wrap = false

  local tty = tty_path()
  local function start_driver(capsfile)
    local argv = {
      BIN, "play", spec_path,
      "--tty", tty,
      "--socket", S.sock,
      "--mode", mode,
      "--log", LOG,
    }
    if capsfile then
      argv[#argv + 1] = "--caps"
      argv[#argv + 1] = capsfile
    end
    S.job = vim.fn.jobstart(argv, {
      on_exit = function()
        S.job = nil
      end,
    })
    if S.job <= 0 then
      notify("driver failed to start: " .. BIN)
      M.stop()
      S.outcome = { refused = true, name = "sprite_driver_failed",
        message = "driver failed to start: " .. BIN }
      return
    end
    S.outcome = { started = true }
    -- wait briefly for the socket, then connect and anchor
    local tries = 0
    local wait = uv.new_timer()
    wait:start(50, 50, function()
      tries = tries + 1
      if uv.fs_stat(S.sock) or tries > 40 then
        wait:stop() wait:close()
        vim.schedule(function()
          local ok, chan = pcall(vim.fn.sockconnect, "pipe", S.sock, { rpc = false })
          if ok then S.chan = chan end
          push_anchor()
        end)
      end
    end)
  end
  collect_caps(start_driver)
  -- layout watch: floats move only via window ops; poll position cheaply
  S.watch_timer = uv.new_timer()
  S.watch_timer:start(300, 250, function() vim.schedule(push_anchor) end)
  local grp = vim.api.nvim_create_augroup("SpriteSurface", { clear = true })
  vim.api.nvim_create_autocmd({ "VimResized" }, {
    group = grp,
    callback = function()
      reposition_float()
      S.last_anchor = nil
      vim.defer_fn(push_anchor, 60)
    end,
  })
  vim.api.nvim_create_autocmd({ "WinScrolled", "WinResized" }, {
    group = grp,
    callback = function()
      -- settle, then re-anchor (a re-place re-binds the image to the
      -- float's current screen lines)
      vim.defer_fn(push_anchor, 170)
    end,
  })
  vim.api.nvim_create_autocmd({ "FocusGained" }, {
    group = grp,
    callback = function()
      -- focus return / alt-screen round-trips can clear placements
      -- (register M7): force a re-place at the current anchor.
      send("reanchor")
      S.last_anchor = nil
      vim.defer_fn(push_anchor, 60)
    end,
  })
  notify(string.format("started mode=%s spec=%s socket=%s", mode, spec_path, S.sock))
end

--- Fold adaptation: the terminal outcome of the latest M.start —
--- a refusal table, { started = true }, or nil while the start is
--- still pending (geometry retries, the caps probe, socket wait).
function M.outcome()
  return S.outcome
end

function M.stop()
  M.still_stop()
  if S.watch_timer then S.watch_timer:stop() S.watch_timer:close() S.watch_timer = nil end
  send("stop")
  if S.chan then pcall(vim.fn.chanclose, S.chan) S.chan = nil end
  if S.win and vim.api.nvim_win_is_valid(S.win) then
    vim.api.nvim_win_close(S.win, true)
  end
  S.win, S.buf, S.last_anchor = nil, nil, nil
  vim.api.nvim_create_augroup("SpriteSurface", { clear = true })
  notify("stopped")
  return M.state_table()
end

local function log_tail()
  local f = io.open(LOG, "r")
  local tail = {}
  if f then
    for line in f:lines() do
      tail[#tail + 1] = line
      if #tail > 8 then table.remove(tail, 1) end
    end
    f:close()
  end
  return tail
end

--- Fold adaptation: the session state as data — the shape the
--- broker's sprite_state returns, and what sprite_show and
--- sprite_stop answer with. `driver_job` is absent while no driver
--- runs (a nil table value), `still` reports a displayed still.
function M.state_table()
  return {
    running = S.job ~= nil,
    mode = S.mode or "",
    socket = S.sock or "",
    driver_job = S.job,
    still = still.id ~= nil,
    log_tail = log_tail(),
  }
end

function M.state()
  notify(string.format("mode=%s job=%s socket=%s | driver log tail: %s",
    tostring(S.mode), tostring(S.job), tostring(S.sock), table.concat(log_tail(), " | ")))
end

-- input latency burst (same method as the v1–v3 demos, for the gates)
local burst = { times = {}, feeding = false }
vim.api.nvim_create_autocmd("TextChangedI", {
  callback = function()
    if burst.feeding then burst.times[#burst.times + 1] = uv.hrtime() end
  end,
})
function M.latency_burst(tag, done)
  burst.times, burst.feeding = {}, true
  vim.cmd("startinsert")
  local i, n = 0, 40
  local t = uv.new_timer()
  t:start(30, 5, function()
    i = i + 1
    if i > n then
      t:stop() t:close()
      vim.schedule(function()
        vim.cmd("stopinsert")
        burst.feeding = false
        local iv = {}
        for k = 2, #burst.times do iv[#iv + 1] = (burst.times[k] - burst.times[k - 1]) / 1e6 end
        table.sort(iv)
        local med = iv[#iv > 0 and math.ceil(#iv / 2) or 0] or -1
        local f = io.open(LOG, "a")
        if f then
          f:write(string.format("BURST %s median=%.2f max=%.2f n=%d\n",
            tag, med, iv[#iv] or -1, #burst.times))
          f:close()
        end
        if done then done() end
      end)
      return
    end
    vim.schedule(function() vim.api.nvim_input("x") end)
  end)
end

vim.api.nvim_create_user_command("SpriteSurfaceStart", function(opts)
  M.start(opts.args ~= "" and opts.args or "float")
end, { nargs = "?" })
vim.api.nvim_create_user_command("SpriteSurfaceStop", function() M.stop() end, {})
vim.api.nvim_create_user_command("SpriteSurfaceState", function() M.state() end, {})
vim.api.nvim_create_user_command("SpriteSurfaceStill", function(opts)
  M.still(opts.args)
end, { nargs = 1, complete = "file" })
vim.api.nvim_create_user_command("SpriteSurfaceStillStop", function() M.still_stop() end, {})

-- Fold adaptation (periscope): publish the module so the broker's
-- loader chunk reuses this exact copy — one state table — instead
-- of loading a second bridge whose state would split from this one.
_G.__periscope_sprite_surface = M

return M
