-- sprite_overlay.lua — the thin nvim shim for the sprite-overlay crate.
--
-- The editor's only jobs: own a borderless float (the layout object /
-- anchor), report its position to the crate via an anchor file, pass
-- the host terminal's identity through the environment, and start/stop
-- the crate's `play` runtime as a job. All layout, playback and
-- front-end decisions live in the Rust crate — no logic here.
--
-- Usage (on demand; nothing belongs in config startup):
--   :luafile <crate>/lua/sprite_overlay.lua
--   :SpriteOverlayStart   :SpriteOverlayStop
-- Env it honours: SPRITE_OVERLAY_BIN, SPRITE_OVERLAY_SPEC.

local M = {}

local BIN = vim.env.SPRITE_OVERLAY_BIN or "sprite-overlay"
local SPEC = vim.env.SPRITE_OVERLAY_SPEC
local SEAT = vim.fn.stdpath("state") .. "/sprite-overlay"
vim.fn.mkdir(SEAT, "p")
local ANCHOR_FILE = SEAT .. "/anchor.txt"
local LOG_FILE = SEAT .. "/play.log"

local state = { win = nil, buf = nil, job = nil }

local function tty_path()
  -- The pty slave path behind fd/1 — never /dev/tty (ENXIO in foot
  -- children; the demo records carry the full story).
  local link = vim.uv.fs_readlink("/proc/self/fd/1")
  return link
end

local function write_anchor()
  if not (state.win and vim.api.nvim_win_is_valid(state.win)) then return end
  -- The float's CONFIGURED position, not nvim_win_get_position: the
  -- latter is rounded to whole cells, which threw away sub-cell
  -- motion before the crate ever saw it — the anchor path's half of
  -- the stutter-stepping defect (cured 2026-12-19). get_config
  -- returns row/col exactly as set, fractions included, and the
  -- crate converts them through its cell size into the placement's
  -- sub-cell pixel offset.
  local cfg = vim.api.nvim_win_get_config(state.win)
  local row, col = cfg.row, cfg.col
  if row == nil or col == nil then
    local pos = vim.api.nvim_win_get_position(state.win) -- (row, col), 0-based cells
    row, col = pos[1], pos[2]
  end
  local f = io.open(ANCHOR_FILE, "w")
  if f then
    f:write(string.format("%s %s\n", tostring(row), tostring(col)))
    f:close()
  end
end

function M.start()
  if state.job then return end
  if not SPEC then
    vim.notify("sprite-overlay: SPRITE_OVERLAY_SPEC is not set", vim.log.levels.ERROR)
    return
  end
  local tty = tty_path()
  if not tty then
    -- Embedded GUI host class (Neovide embedded: fd/1 is a pipe): the
    -- crate would abstain; abstain here too, cleanly and silently.
    vim.notify("sprite-overlay: no tty behind fd/1 — abstaining (GUI host)", vim.log.levels.WARN)
    return
  end
  state.buf = vim.api.nvim_create_buf(false, true)
  state.win = vim.api.nvim_open_win(state.buf, false, {
    relative = "editor",
    row = vim.o.lines - 18,
    col = vim.o.columns - 30,
    width = 28,
    height = 16,
    style = "minimal",
    border = "none",
    focusable = false,
  })
  write_anchor()
  local geo = vim.api.nvim_list_uis()[1] or {}
  local job = vim.fn.jobstart({
    BIN, "play",
    "--spec", SPEC,
    "--tty", tty,
    "--anchor-file", ANCHOR_FILE,
    "--log", LOG_FILE,
    "--seconds", "3600",
    "--pixels", string.format("%dx%d", geo.width or 0, geo.height or 0),
  }, {
    env = {
      TERM = vim.env.TERM,
      TERM_PROGRAM = vim.env.TERM_PROGRAM,
    },
    on_exit = function() state.job = nil end,
  })
  if job <= 0 then
    vim.notify("sprite-overlay: failed to start the crate runtime", vim.log.levels.ERROR)
    return
  end
  state.job = job
  local group = vim.api.nvim_create_augroup("SpriteOverlayShim", { clear = true })
  vim.api.nvim_create_autocmd({ "WinScrolled", "VimResized", "CursorMoved" }, {
    group = group,
    callback = write_anchor,
  })
end

function M.stop()
  if state.job then
    vim.fn.jobstop(state.job)
    state.job = nil
  end
  if state.win and vim.api.nvim_win_is_valid(state.win) then
    vim.api.nvim_win_close(state.win, true)
  end
  state.win, state.buf = nil, nil
  pcall(vim.api.nvim_del_augroup_by_name, "SpriteOverlayShim")
end

M.write_anchor = write_anchor

vim.api.nvim_create_user_command("SpriteOverlayStart", M.start, {})
vim.api.nvim_create_user_command("SpriteOverlayStop", M.stop, {})

return M
