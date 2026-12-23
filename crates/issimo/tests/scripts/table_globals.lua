-- `table.sort` and `table.move` are written in Lua, but must not depend on global variables.
local saved_type, saved_error, saved_tonumber = type, error, tonumber
type, error, tonumber = nil, nil, nil

local t = {3, 1, 2}
table.sort(t)
local sorted = t[1] == 1 and t[2] == 2 and t[3] == 3
local moved = table.move({1, 2}, 1, 2, 2)
local ok, message = pcall(table.sort, 5)
local ok2, message2 = pcall(table.move, {}, 1, 1, 1, 5)

type, error, tonumber = saved_type, saved_error, saved_tonumber
assert(sorted)
assert(moved[2] == 1 and moved[3] == 2)
assert(not ok and message == "bad argument #1 to 'sort' (table expected, got number)", message)
assert(not ok2 and string.find(message2, "bad argument #5 to 'move' (table expected, got number)", 1, true), message2)
