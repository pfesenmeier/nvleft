-- LSP hover drawn as rendered Markdown, installed with `markdown_hover` on.
--
-- vim.lsp.buf.hover() opens its float with vim.lsp.util.open_floating_preview,
-- which, in this order, opens the float without entering it, sets
-- w:['textDocument/hover'], and sets the buffer's filetype to markdown when
-- the contents are Markdown. So a FileType autocmd finds hover windows,
-- however hover was started, without wrapping any Neovim function. It leaves
-- out signature help, plain-text hovers and diagnostic floats.
local api = vim.api

api.nvim_create_autocmd('FileType', {
  group = api.nvim_create_augroup('nvright_markdown_hover', { clear = true }),
  pattern = 'markdown',
  callback = function(ev)
    local md = rawget(_G, 'nvright_markdown')
    if not md then
      return
    end
    for _, win in ipairs(vim.fn.win_findbuf(ev.buf)) do
      if vim.w[win]['textDocument/hover'] ~= nil then
        pcall(md.attach, win, { fit = true })
      end
    end
  end,
})

-- <C-f> and <C-b> scroll an open hover down and up by half its height, and
-- are themselves otherwise. A mapping of the user's own on them is kept; to
-- map other keys, call `_G.nvright_markdown.scroll(nil, rows)`, which
-- returns false when no hover is open.
for key, sign in pairs({ ['<C-f>'] = 1, ['<C-b>'] = -1 }) do
  if vim.fn.maparg(key, 'n') == '' then
    vim.keymap.set('n', key, function()
      local md = rawget(_G, 'nvright_markdown')
      local win = md and md.fit_window()
      if not win then
        return key
      end
      md.scroll(win, sign * math.max(1, math.floor(api.nvim_win_get_height(win) / 2)))
      return ''
    end, { expr = true, desc = 'nvright: scroll the hover' })
  end
end
