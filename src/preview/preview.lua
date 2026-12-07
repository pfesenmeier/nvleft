local api = vim.api

local M = { open = false, buf = nil, dirty = false, timer = nil, attached = {} }
_G.nvright_preview = M

local DEBOUNCE = 30

local function notify(kind, data)
  rpc_notify('nvright_md', kind, data)
end

local function is_markdown(buf)
  return api.nvim_buf_is_valid(buf) and vim.bo[buf].filetype == 'markdown'
end

local function send_text()
  M.dirty = false
  local buf = M.buf
  if not (M.open and buf and api.nvim_buf_is_valid(buf)) then
    return
  end
  local lines = api.nvim_buf_get_lines(buf, 0, -1, false)
  local ok, hl = pcall(_G.nvright_md_core.code_highlights, lines)
  notify('text', {
    path = api.nvim_buf_get_name(buf),
    distro = vim.env.WSL_DISTRO_NAME or '',
    lines = lines,
    hl = ok and hl or {},
  })
end

local function tracked_window()
  local win = api.nvim_get_current_win()
  if api.nvim_win_get_buf(win) == M.buf then
    return win
  end
  for _, w in ipairs(api.nvim_tabpage_list_wins(0)) do
    if api.nvim_win_get_buf(w) == M.buf then
      return w
    end
  end
end

local function send_view()
  if not (M.open and M.buf and api.nvim_buf_is_valid(M.buf)) then
    return
  end
  local win = tracked_window()
  if not win then
    return
  end
  local info = vim.fn.getwininfo(win)[1]
  notify('view', {
    topline = info.topline,
    botline = info.botline,
    lines = api.nvim_buf_line_count(M.buf),
  })
end

local function schedule_text()
  M.dirty = true
  M.timer = M.timer or vim.uv.new_timer()
  M.timer:stop()
  M.timer:start(DEBOUNCE, 0, vim.schedule_wrap(function()
    if M.dirty then
      send_text()
      send_view()
    end
  end))
end

local function track(buf)
  M.buf = buf
  if not M.attached[buf] then
    M.attached[buf] = true
    api.nvim_buf_attach(buf, false, {
      on_lines = function(_, b)
        if not M.open then
          M.attached[b] = nil
          return true
        end
        if b == M.buf then
          schedule_text()
        end
      end,
      on_reload = function(_, b)
        if b == M.buf then
          schedule_text()
        end
      end,
      on_detach = function(_, b)
        M.attached[b] = nil
      end,
    })
  end
  send_text()
  send_view()
end

function M.toggle(on)
  if on == nil then
    on = not M.open
  end
  M.open = on
  notify('open', on)
  if not on then
    return
  end
  _G.nvright_md_core.send_theme()
  local buf = api.nvim_get_current_buf()
  if is_markdown(buf) then
    track(buf)
  elseif M.buf and api.nvim_buf_is_valid(M.buf) then
    track(M.buf)
  end
end

function M.goto_line(line)
  local win = M.buf and api.nvim_buf_is_valid(M.buf) and tracked_window()
  if not win then
    return
  end
  api.nvim_set_current_win(win)
  line = math.max(1, math.min(line, api.nvim_buf_line_count(M.buf)))
  api.nvim_win_set_cursor(win, { line, 0 })
end

function M.open_file(target)
  local win = M.buf and api.nvim_buf_is_valid(M.buf) and tracked_window()
  if not win then
    return
  end
  local path = target
  if not vim.startswith(path, '/') then
    local dir = vim.fs.dirname(api.nvim_buf_get_name(M.buf))
    path = vim.fs.normalize(dir .. '/' .. target)
  end
  if not vim.uv.fs_stat(path) then
    vim.notify('nvright: file not found: ' .. path, vim.log.levels.WARN)
    return
  end
  api.nvim_set_current_win(win)
  vim.cmd.edit(vim.fn.fnameescape(path))
end

local group = api.nvim_create_augroup('nvright_preview', { clear = true })
api.nvim_create_autocmd({ 'BufEnter', 'FileType' }, {
  group = group,
  callback = function(ev)
    if M.open and ev.buf == api.nvim_get_current_buf() and is_markdown(ev.buf) and ev.buf ~= M.buf then
      track(ev.buf)
    end
  end,
})
api.nvim_create_autocmd({ 'WinScrolled', 'WinEnter', 'BufWinEnter' }, {
  group = group,
  callback = function()
    if M.open then
      send_view()
    end
  end,
})
api.nvim_create_user_command('NvrightPreview', function(opts)
  M.toggle(opts.bang and false or nil)
end, { bang = true, desc = 'nvright: markdown preview (! closes it)' })
