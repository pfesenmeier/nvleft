-- Reports what the Dock icon shows: the number of errors, LSP progress, and
-- when to ask for attention. Installed by nvright on macOS.
local chan = ...
local progress = {}
local pending = false

local function send()
  pending = false
  local errors = #vim.diagnostic.get(nil, { severity = vim.diagnostic.severity.ERROR })
  local percent = -1
  for _, p in pairs(progress) do
    percent = percent < 0 and p or math.min(percent, p)
  end
  pcall(vim.rpcnotify, chan, 'nvright_badge', errors, percent)
end

-- Diagnostics change in bursts while typing: report at most every 150 ms.
local function schedule()
  if not pending then
    pending = true
    vim.defer_fn(send, 150)
  end
end

-- Bounces the Dock icon once if nvright isn't the focused app.
_G.nvright_attention = function()
  pcall(vim.rpcnotify, chan, 'nvright_attention')
end

local group = vim.api.nvim_create_augroup('nvright_dock', { clear = true })
vim.api.nvim_create_autocmd('DiagnosticChanged', { group = group, callback = schedule })
vim.api.nvim_create_autocmd('LspProgress', {
  group = group,
  callback = function(ev)
    local params = ev.data and ev.data.params or {}
    local value = params.value
    if type(value) ~= 'table' or params.token == nil then
      return
    end
    local key = tostring(ev.data.client_id) .. ':' .. tostring(params.token)
    if value.kind == 'end' then
      progress[key] = nil
    elseif type(value.percentage) == 'number' then
      progress[key] = math.floor(value.percentage)
    end
    schedule()
  end,
})
-- A build or test run in a terminal finished.
vim.api.nvim_create_autocmd('TermClose', { group = group, callback = _G.nvright_attention })
