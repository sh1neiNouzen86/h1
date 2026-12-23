-- H1 battle plans share the .bp extension with Android Blueprint files,
-- which Neovim already calls filetype "bp". A battle plan is told apart
-- by its first line that is neither blank nor a comment.
local function detect_line(line)
  if line:match("^%s*$")
    or line:match("^%s*#")
    or line:match("^%s*//") then
    return nil
  end
  if line:match("^%s*battleplan%s") then
    return "battleplan"
  end
  return "bp"
end

vim.filetype.add({
  extension = {
    bp = function(path, bufnr)
      if bufnr and vim.api.nvim_buf_is_valid(bufnr) then
        local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
        if #lines > 1 or (lines[1] and lines[1] ~= "") then
          for _, line in ipairs(lines) do
            local ft = detect_line(line)
            if ft then
              return ft
            end
          end
          return "bp"
        end
      end
      local file = path and io.open(path, "r") or nil
      if file then
        for line in file:lines() do
          local ft = detect_line(line)
          if ft then
            file:close()
            return ft
          end
        end
        file:close()
      end
      return "bp"
    end,
  },
})
