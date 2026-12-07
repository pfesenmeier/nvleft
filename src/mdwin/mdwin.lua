-- Windows drawn by nvright as rendered Markdown. A plugin attaches a window,
-- looking the table up when it opens the window, so that it does nothing
-- outside nvright:
--
--   local md = rawget(_G, 'nvright_markdown')
--   if md then md.attach(win, { path = file }) end
--
-- An attached window is rendered (drawn by nvright) or raw (Neovim's cells):
--   1. It starts rendered.
--   2. The first time the cursor enters it after it's attached, it turns raw.
--   3. While the cursor is in it, <Tab> toggles rendered and raw.
--
-- The window stays a Neovim window: its size, border, focus and keys are
-- Neovim's. It is let go when it closes or shows another buffer.
local api = vim.api
local uv = vim.uv or vim.loop

local M = { wins = {}, bufs = {} }
_G.nvright_markdown = M

local DEBOUNCE = 30
local TAB_DESC = 'nvright: rendered or raw Markdown'
local detach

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

-- Neovim's LSP floats draw a thematic break as a row of '─', and such a row
-- is almost never meant as Markdown.
local function unrule(line)
  if line ~= '' and (line:gsub('─', '')) == '' then
    return '---'
  end
  return line
end

local function send_text(win)
  local w = M.wins[win]
  if not w then
    return
  end
  w.dirty = false
  if not (api.nvim_win_is_valid(win) and api.nvim_buf_is_valid(w.buf)) then
    return detach(win)
  end
  local lines = api.nvim_buf_get_lines(w.buf, 0, -1, false)
  for i, line in ipairs(lines) do
    lines[i] = unrule(line)
  end
  local ok, hl = pcall(_G.nvright_md_core.code_highlights, lines)
  notify('text', {
    win = win,
    path = w.path,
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

-- Switches window `win` between rendered (drawn by nvright) and raw
-- (Neovim's cells).
local function set_rendered(win, on)
  local w = M.wins[win]
  if not w or w.rendered == on then
    return
  end
  w.rendered = on
  notify('rendered', { win = win, on = on })
end

-- <Tab> in an attached window toggles rendered and raw; anywhere else the
-- buffer is shown, it is <Tab>.
local function map_tab(buf)
  vim.keymap.set('n', '<Tab>', function()
    local win = api.nvim_get_current_win()
    local w = M.wins[win]
    if not w then
      return '<Tab>'
    end
    set_rendered(win, not w.rendered)
    return ''
  end, { buffer = buf, expr = true, desc = TAB_DESC })
end

local function unmap_tab(buf)
  if #showing(buf) > 0 or not api.nvim_buf_is_valid(buf) then
    return
  end
  local map = vim.fn.maparg('<Tab>', 'n', false, true)
  if map.buffer == 1 and map.desc == TAB_DESC then
    pcall(vim.keymap.del, 'n', '<Tab>', { buffer = buf })
  end
end

-- Draws window `win` as Neovim cells again, once it closed or shows another
-- buffer.
detach = function(win)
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
  if api.nvim_buf_is_valid(w.buf) then
    api.nvim_buf_call(w.buf, function()
      unmap_tab(w.buf)
    end)
  end
end

-- Draws window `win` (0 or nil: the current one) as rendered Markdown, until
-- it closes or shows another buffer. `opts.path`: the file relative images
-- and links are relative to; default: the buffer's name. Calling it again on
-- an attached window makes it rendered again, as if just attached. Returns
-- whether it was attached. `opts.fit`: nvright sets the height of the float
-- to what its rendered document needs, as for hover, whose size Neovim
-- picked for the raw text.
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
  local path = type(opts.path) == 'string' and opts.path or api.nvim_buf_get_name(buf)
  if path ~= '' then
    path = vim.fn.fnamemodify(path, ':p')
  end
  local fit = opts.fit == true
  M.wins[win] = { buf = buf, path = path, rendered = true, entered = false, fit = fit }
  notify('attach', { win = win, fit = fit })
  map_tab(buf)
  track(buf)
  send_text(win)
  return true
end

-- For the GUI. Opens `target`, a file a link of window `win`'s document
-- points to, relative to its `path`, in the window the user was last in that is
-- not a float.
function M.open_file(win, target)
  local w = M.wins[win]
  local name = w and w.path or ''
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

-- The most of the editor's height a float attached with `fit` takes.
M.fit_max = 0.5

-- For the GUI. Sets the height of float `win`, attached with `fit`, to the
-- `rows` its document needs, as far as there is room on its side of the
-- cursor, so it never covers it, and no more than `fit_max` of the editor.
-- nvright scrolls what doesn't fit: see `scroll`.
function M.fit(win, rows)
  local w = M.wins[win]
  if not (w and w.fit and api.nvim_win_is_valid(win)) then
    return
  end
  local config = api.nvim_win_get_config(win)
  if config.relative == '' then
    return
  end
  local border = inset(win)
  local edges = border[1] + border[3]
  local editor = vim.o.lines - vim.o.cmdheight
  -- Its outer top row, border included.
  local top = api.nvim_win_get_position(win)[1]
  local room
  if (config.anchor or 'NW'):sub(1, 1) == 'S' then
    -- Grows up from where its bottom is.
    room = top + config.height
  else
    room = editor - top - edges
  end
  local most = math.max(1, math.floor(editor * M.fit_max) - edges)
  api.nvim_win_set_config(win, { height = math.max(1, math.min(rows, room, most)) })
end

-- The float attached with `fit`, as hover is, drawn rendered in the current
-- tab page, if there is one.
function M.fit_window()
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local w = M.wins[win]
    if w and w.fit and w.rendered then
      return win
    end
  end
end

-- Scrolls the rendered document of float `win` (nil: `fit_window()`), which
-- nvright scrolls itself, by `rows` (negative: up; default: half the float).
-- Returns whether there was one to scroll.
function M.scroll(win, rows)
  win = win or M.fit_window()
  local w = win and M.wins[win]
  if not (w and w.fit and w.rendered and api.nvim_win_is_valid(win)) then
    return false
  end
  rows = rows or math.max(1, math.floor(api.nvim_win_get_height(win) / 2))
  notify('scroll', { win = win, rows = rows })
  return true
end

-- For the GUI. Scrolls window `win` so that its line `line` (1-based) is at
-- the top: a link to a heading of its document.
function M.show_line(win, line)
  if not (M.wins[win] and api.nvim_win_is_valid(win)) then
    return
  end
  line = math.max(1, math.min(line, api.nvim_buf_line_count(api.nvim_win_get_buf(win))))
  api.nvim_win_call(win, function()
    api.nvim_win_set_cursor(win, { line, 0 })
    vim.fn.winrestview({ topline = line })
  end)
end

local group = api.nvim_create_augroup('nvright_mdwin', { clear = true })
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(ev)
    local win = tonumber(ev.match)
    if win and M.wins[win] then
      detach(win)
    end
  end,
})
-- Rule 2: the first time the cursor enters an attached window, it turns raw.
api.nvim_create_autocmd('WinEnter', {
  group = group,
  callback = function()
    local win = api.nvim_get_current_win()
    local w = M.wins[win]
    if w and not w.entered then
      w.entered = true
      set_rendered(win, false)
    end
  end,
})
api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function()
    for win, w in pairs(M.wins) do
      if not api.nvim_win_is_valid(win) or api.nvim_win_get_buf(win) ~= w.buf then
        detach(win)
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
