-- Windows drawn by nvright as rendered Markdown. A plugin attaches a window,
-- guarded so that it does nothing outside nvright:
--
--   if _G.nvright_markdown then _G.nvright_markdown.attach(win, { fit = 'shrink' }) end
--
-- Options:
--   fit = 'scroll'   follow the window's view of its buffer (default)
--         'shrink'   make the text smaller until the whole buffer fits
--   size = n         text size in points (default: the preview's)
--   focused = 'raw'  show the window's cells while it has the cursor
--
-- The window stays a Neovim window: its size, border, focus and keys are
-- Neovim's. It is detached when it closes or shows another buffer.
local api = vim.api
local uv = vim.uv or vim.loop

local M = { wins = {}, bufs = {}, hover = false }
_G.nvright_markdown = M

local DEBOUNCE = 30

local function notify(kind, data)
  rpc_notify('nvright_mdwin', kind, data)
end

-- The border's cells on each side of `win`: top, right, bottom, left.
local function inset(win)
  local ok, config = pcall(api.nvim_win_get_config, win)
  local border = ok and config.border
  if type(border) == 'string' then
    if border == '' or border == 'none' then
      return { 0, 0, 0, 0 }
    elseif border == 'shadow' then
      return { 0, 1, 1, 0 }
    end
    return { 1, 1, 1, 1 }
  end
  if type(border) ~= 'table' or #border == 0 then
    return { 0, 0, 0, 0 }
  end
  -- Eight characters clockwise from the top left, repeated when fewer.
  local function side(i)
    local char = border[(i - 1) % #border + 1]
    if type(char) == 'table' then
      char = char[1]
    end
    return (char and char ~= '') and 1 or 0
  end
  return { side(2), side(4), side(6), side(8) }
end

local function send_text(win)
  local w = M.wins[win]
  if not w then
    return
  end
  w.dirty = false
  if not (api.nvim_win_is_valid(win) and api.nvim_buf_is_valid(w.buf)) then
    return M.detach(win)
  end
  local lines = api.nvim_buf_get_lines(w.buf, 0, -1, false)
  local ok, hl = pcall(_G.nvright_md_core.code_highlights, lines)
  notify('text', {
    win = win,
    path = api.nvim_buf_get_name(w.buf),
    distro = vim.env.WSL_DISTRO_NAME or '',
    lines = lines,
    hl = ok and hl or {},
    inset = inset(win),
  })
end

local function schedule_text(win)
  local w = M.wins[win]
  if not w then
    return
  end
  w.dirty = true
  w.timer = w.timer or uv.new_timer()
  w.timer:stop()
  w.timer:start(DEBOUNCE, 0, vim.schedule_wrap(function()
    if M.wins[win] == w and w.dirty then
      send_text(win)
    end
  end))
end

-- The attached windows that show `buf`.
local function showing(buf)
  local wins = {}
  for win, w in pairs(M.wins) do
    if w.buf == buf then
      wins[#wins + 1] = win
    end
  end
  return wins
end

local function track(buf)
  if M.bufs[buf] then
    return
  end
  M.bufs[buf] = true
  api.nvim_buf_attach(buf, false, {
    on_lines = function(_, b)
      local wins = showing(b)
      if #wins == 0 then
        M.bufs[b] = nil
        return true
      end
      for _, win in ipairs(wins) do
        schedule_text(win)
      end
    end,
    on_reload = function(_, b)
      for _, win in ipairs(showing(b)) do
        schedule_text(win)
      end
    end,
    on_detach = function(_, b)
      M.bufs[b] = nil
    end,
  })
end

-- Draws window `win` (0 or nil: the current one) as rendered Markdown, until
-- it closes, shows another buffer or `detach` is called. Returns whether it
-- was attached.
function M.attach(win, opts)
  opts = opts or {}
  if win == nil or win == 0 then
    win = api.nvim_get_current_win()
  end
  if not api.nvim_win_is_valid(win) then
    return false
  end
  local old = M.wins[win]
  if old and old.timer then
    old.timer:stop()
    old.timer:close()
  end
  local buf = api.nvim_win_get_buf(win)
  M.wins[win] = { buf = buf }
  notify('attach', {
    win = win,
    fit = opts.fit == 'shrink' and 'shrink' or 'scroll',
    size = tonumber(opts.size),
    focused = opts.focused == 'raw' and 'raw' or 'rendered',
  })
  track(buf)
  send_text(win)
  return true
end

-- Draws window `win` as Neovim cells again.
function M.detach(win)
  local w = M.wins[win]
  if not w then
    return
  end
  if w.timer then
    w.timer:stop()
    w.timer:close()
  end
  M.wins[win] = nil
  notify('detach', { win = win })
end

function M.is_attached(win)
  if win == nil or win == 0 then
    win = api.nvim_get_current_win()
  end
  return M.wins[win] ~= nil
end

-- Opens `target`, a file a link of window `win`'s document points to,
-- relative to its buffer's file, in the window the user was last in that is
-- not a float.
function M.open_file(win, target)
  local w = M.wins[win]
  local name = w and api.nvim_buf_is_valid(w.buf) and api.nvim_buf_get_name(w.buf) or ''
  local path = target
  if not vim.startswith(path, '/') then
    local dir = name ~= '' and vim.fs.dirname(name) or vim.fn.getcwd()
    path = vim.fs.normalize(dir .. '/' .. target)
  end
  if not (vim.uv or vim.loop).fs_stat(path) then
    vim.notify('nvright: file not found: ' .. path, vim.log.levels.WARN)
    return
  end
  local function floating(w)
    return api.nvim_win_get_config(w).relative ~= ''
  end
  local dest = api.nvim_get_current_win()
  if floating(dest) then
    local prev = vim.fn.win_getid(vim.fn.winnr('#'))
    dest = (prev ~= 0 and not floating(prev)) and prev or nil
    if not dest then
      for _, w in ipairs(api.nvim_tabpage_list_wins(0)) do
        if not floating(w) then
          dest = w
          break
        end
      end
    end
  end
  if not dest then
    return
  end
  api.nvim_set_current_win(dest)
  vim.cmd.edit(vim.fn.fnameescape(path))
end

-- LSP hover: the floats that vim.lsp.util.open_floating_preview opens for
-- Markdown, while `hover` is on. The rendered text is shown until the float
-- is entered, then its cells, to select from.
local function wrap_hover()
  if M.wrapped then
    return
  end
  local ok, util = pcall(require, 'vim.lsp.util')
  if not (ok and type(util) == 'table' and util.open_floating_preview) then
    return
  end
  M.wrapped = true
  local open = util.open_floating_preview
  util.open_floating_preview = function(contents, syntax, opts, ...)
    local buf, win = open(contents, syntax, opts, ...)
    if M.hover and syntax == 'markdown' and type(win) == 'number' and api.nvim_win_is_valid(win) then
      pcall(M.attach, win, { focused = 'raw' })
    end
    return buf, win
  end
end

function M.set_hover(on)
  M.hover = on and true or false
  if M.hover then
    wrap_hover()
  end
end

-- The GUI may have asked for hover before this was installed.
if vim.g.nvright_markdown_hover then
  M.set_hover(true)
end

local group = api.nvim_create_augroup('nvright_mdwin', { clear = true })
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev)
    local win = tonumber(ev.match)
    if win and M.wins[win] then
      M.detach(win)
    end
  end,
})
api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function()
    for win, w in pairs(M.wins) do
      if not api.nvim_win_is_valid(win) or api.nvim_win_get_buf(win) ~= w.buf then
        M.detach(win)
      end
    end
  end,
})
-- New code colours.
api.nvim_create_autocmd('ColorScheme', {
  group = group,
  callback = function()
    for win in pairs(M.wins) do
      schedule_text(win)
    end
  end,
})
-- Maybe a new border.
api.nvim_create_autocmd('WinResized', {
  group = group,
  callback = function()
    for _, win in ipairs(vim.v.event.windows or {}) do
      if M.wins[win] then
        schedule_text(win)
      end
    end
  end,
})
