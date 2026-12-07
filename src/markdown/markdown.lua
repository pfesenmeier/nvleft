-- Shared by the markdown preview and by windows drawn as Markdown: the
-- highlighting of fenced code, and the colours of the theme.
local api = vim.api

local M = {}
_G.nvright_md_core = M

local hl_cache = {}
local function group_style(name)
  local cached = hl_cache[name]
  if cached ~= nil then
    return cached
  end
  local style = false
  local probe = name
  while probe do
    local ok, hl = pcall(api.nvim_get_hl, 0, { name = probe, link = false })
    if ok and hl.fg then
      style = { hl.fg, (hl.bold and 1 or 0) + (hl.italic and 2 or 0) }
      break
    end
    probe = probe:match('^(.+)%.[^.]+$')
  end
  hl_cache[name] = style
  return style
end

local lang_cache = {}
local function fence_lang(info)
  local cached = lang_cache[info]
  if cached ~= nil then
    return cached
  end
  local lang = false
  local candidates = { vim.treesitter.language.get_lang(info) or info }
  local ft = vim.filetype.match({ filename = 'x.' .. info })
  if ft then
    candidates[#candidates + 1] = vim.treesitter.language.get_lang(ft) or ft
  end
  for _, name in ipairs(candidates) do
    if pcall(vim.treesitter.language.add, name) and pcall(vim.treesitter.query.get, name, 'highlights') then
      lang = name
      break
    end
  end
  lang_cache[info] = lang
  return lang
end

local function block_highlights(lang, text)
  local out = {}
  local ok, parser = pcall(vim.treesitter.get_string_parser, text, lang)
  if not ok then
    return out
  end
  local trees = parser:parse()
  local query = vim.treesitter.query.get(lang, 'highlights')
  if not (trees and trees[1] and query) then
    return out
  end
  for id, node in query:iter_captures(trees[1]:root(), text, 0, -1) do
    local capture = query.captures[id]
    if capture:sub(1, 1) ~= '_' and capture ~= 'spell' and capture ~= 'nospell' then
      local style = group_style('@' .. capture .. '.' .. lang)
      if style then
        local r0, c0, r1, c1 = node:range()
        local n = #out
        out[n + 1], out[n + 2], out[n + 3], out[n + 4] = r0, c0, r1, c1
        out[n + 5], out[n + 6] = style[1], style[2]
      end
    end
  end
  return out
end

local block_cache = {}
local function code_highlights(lines)
  local out = {}
  local cache = {}
  local i, n = 1, #lines
  while i <= n do
    local indent, fence, info = lines[i]:match('^( ? ? ?)(```+)%s*([%w_+#.-]*)')
    if not fence then
      indent, fence, info = lines[i]:match('^( ? ? ?)(~~~+)%s*([%w_+#.-]*)')
    end
    if fence then
      local close = '^' .. indent:gsub(' ', ' ?') .. fence:sub(1, 1):rep(#fence) .. '+%s*$'
      local j = i + 1
      while j <= n and not lines[j]:match(close) do
        j = j + 1
      end
      local lang = info ~= '' and fence_lang(info:lower())
      if lang and j > i + 1 then
        local text = table.concat(lines, '\n', i + 1, j - 1)
        local key = lang .. '\0' .. text
        local hl = block_cache[key] or block_highlights(lang, text)
        cache[key] = hl
        for k = 1, #hl, 6 do
          local m = #out
          out[m + 1], out[m + 2] = hl[k] + i, hl[k + 1]
          out[m + 3], out[m + 4] = hl[k + 2] + i, hl[k + 3]
          out[m + 5], out[m + 6] = hl[k + 4], hl[k + 5]
        end
      end
      i = j + 1
    else
      i = i + 1
    end
  end
  block_cache = cache
  return out
end

local function color(names, attr)
  for _, name in ipairs(names) do
    local ok, hl = pcall(api.nvim_get_hl, 0, { name = name, link = false })
    if ok and hl[attr] then
      return hl[attr]
    end
  end
end

local function send_theme()
  hl_cache = {}
  block_cache = {}
  local function heading(n)
    return color({ '@markup.heading.' .. n .. '.markdown', '@markup.heading.' .. n }, 'fg')
  end
  rpc_notify('nvright_md_theme', {
    fg = color({ 'Normal' }, 'fg'),
    bg = color({ 'Normal' }, 'bg'),
    heading = color({ '@markup.heading.1.markdown', '@markup.heading', 'Title' }, 'fg'),
    heading1 = heading(1),
    heading2 = heading(2),
    heading3 = heading(3),
    heading4 = heading(4),
    heading5 = heading(5),
    heading6 = heading(6),
    note = color({ 'DiagnosticInfo' }, 'fg'),
    tip = color({ 'DiagnosticOk', 'DiagnosticHint' }, 'fg'),
    important = color({ 'DiagnosticHint', 'Special' }, 'fg'),
    warning = color({ 'DiagnosticWarn', 'WarningMsg' }, 'fg'),
    caution = color({ 'DiagnosticError', 'ErrorMsg' }, 'fg'),
    link = color({ '@markup.link.url', '@markup.link', 'Underlined', 'Identifier' }, 'fg'),
    code = color({ '@markup.raw.markdown_inline', '@markup.raw', 'String' }, 'fg'),
    code_bg = color({ 'CursorLine', 'ColorColumn', 'Pmenu' }, 'bg'),
    quote = color({ '@markup.quote', 'Comment' }, 'fg'),
    muted = color({ 'Comment', 'NonText' }, 'fg'),
    rule = color({ 'WinSeparator', 'VertSplit', 'NonText' }, 'fg'),
  })
end

M.code_highlights = code_highlights
M.send_theme = send_theme

api.nvim_create_autocmd('ColorScheme', {
  group = api.nvim_create_augroup('nvright_md_core', { clear = true }),
  callback = send_theme,
})
send_theme()
