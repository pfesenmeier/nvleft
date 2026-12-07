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
