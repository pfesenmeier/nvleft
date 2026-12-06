-- Keeps 'mousescroll' at one line per notch and reports the real multipliers,
-- which nvright applies itself.
local busy = false
local function sync()
  if busy then
    return
  end
  local s = vim.o.mousescroll
  local ver = tonumber(s:match('ver:(%d+)')) or 3
  local hor = tonumber(s:match('hor:(%d+)')) or 6
  rpc_notify('nvright_wheel', ver, hor)
  busy = true
  vim.o.mousescroll = 'ver:1,hor:1'
  busy = false
end
vim.api.nvim_create_autocmd('OptionSet', {
  group = vim.api.nvim_create_augroup('nvright_wheel', { clear = true }),
  pattern = 'mousescroll',
  desc = 'nvright: wheel multiplier',
  callback = sync,
})
sync()
