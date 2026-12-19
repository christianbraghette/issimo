
-- A basic implementation of table.move, directly ported from
-- PUC-Rio Lua's ltablib.c.  The original file's license is included
-- here:

--[[
/******************************************************************************
* Copyright (C) 1994-2024 Lua.org, PUC-Rio.
*
* Permission is hereby granted, free of charge, to any person obtaining
* a copy of this software and associated documentation files (the
* "Software"), to deal in the Software without restriction, including
* without limitation the rights to use, copy, modify, merge, publish,
* distribute, sublicense, and/or sell copies of the Software, and to
* permit persons to whom the Software is furnished to do so, subject to
* the following conditions:
*
* The above copyright notice and this permission notice shall be
* included in all copies or substantial portions of the Software.
*
* THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
* EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
* MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
* IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
* CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
* TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
* SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
******************************************************************************/
]]

-- The largest integer, like `math.maxinteger`
local MAX <const> = 0x7fffffff

local src, src_base, end_idx, dst_base, dst = ...

if dst == nil then
    dst = src
end

-- The errors are the same as for functions in C, level 2 is the position of the caller.
local function check(value, index, expected)
    if type(value) ~= expected then
        error("bad argument #" .. index .. " to 'move' (" .. expected .. " expected, got " .. type(value) .. ")", 3)
    end
end
local function check_integer(value, index)
    local number = tonumber(value)
    if number == nil then
        check(value, index, "number")
    end
    -- This does not use `math.tointeger`, because the firmware may not have loaded `math`.
    if number % 1 ~= 0 or number < -0x80000000 or number >= 2147483648.0 then
        error("bad argument #" .. index .. " to 'move' (number has no integer representation)", 3)
    end
    return number | 0
end

check(src, 1, "table")
src_base = check_integer(src_base, 2)
end_idx = check_integer(end_idx, 3)
dst_base = check_integer(dst_base, 4)
check(dst, 5, "table")

if end_idx < src_base then
    return dst
end

if src_base <= 0 and end_idx >= MAX + src_base then
    error("bad argument #3 to 'move' (too many elements to move)", 2) -- n would overflow
end

local n = end_idx - src_base + 1   -- number of elements to move

if dst_base > MAX - n + 1 then
    error("bad argument #4 to 'move' (destination wrap around)", 2)
end

if dst_base > end_idx or dst_base <= src_base or dst ~= src then
    for i = 0, n - 1 do
        dst[dst_base + i] = src[src_base + i]
    end
else
    for i = n - 1, 0, -1 do
        dst[dst_base + i] = src[src_base + i]
    end
end

return dst
