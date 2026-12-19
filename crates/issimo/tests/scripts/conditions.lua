-- Conditions are compiled to jumps, without creating a boolean. Compare all of them with the value of the same
-- expression, which is compiled in another way.

local T, F, N = true, false, nil
local log = ""
local function t(name) log = log .. name return true end
local function f(name) log = log .. name return false end

-- All combinations of three values
for i = 0, 7 do
    local a, b, c = i & 1 ~= 0, i & 2 ~= 0, i & 4 ~= 0
    local function check(value, ...)
        for j = 1, select("#", ...) do
            assert((select(j, ...)) == (value and 1 or 2))
        end
    end

    local v, r, w, u
    v = a and b
    if a and b then r = 1 else r = 2 end check(v, r)
    if not (a and b) then r = 2 else r = 1 end check(v, r)
    v = a or b
    if a or b then r = 1 else r = 2 end check(v, r)
    if not (a or b) then r = 2 else r = 1 end check(v, r)
    v = a and b or c
    if a and b or c then r = 1 else r = 2 end
    w = 2 while a and b or c do w = 1 break end
    u = 0 repeat u = u + 1 until a and b or c or u == 2 check(v, r, w, v and u or u)
    v = a and (b or c)
    if a and (b or c) then r = 1 else r = 2 end
    w = 2 while a and (b or c) do w = 1 break end check(v, r, w)
    v = (a or b) and c
    if (a or b) and c then r = 1 else r = 2 end
    w = 2 while (a or b) and c do w = 1 break end check(v, r, w)
    v = not a and not (b or not c)
    if not a and not (b or not c) then r = 1 else r = 2 end check(v, r)
    v = not (a and not b) or not not c
    if not (a and not b) or not not c then r = 1 else r = 2 end check(v, r)
    v = (a and b) == c or a ~= b
    if (a and b) == c or a ~= b then r = 1 else r = 2 end check(v, r)
    v = i > 2 and i < 5 or not (i >= 1) and i <= 7
    if i > 2 and i < 5 or not (i >= 1) and i <= 7 then r = 1 else r = 2 end check(v, r)
    if a then r = 1 elseif b and c then r = 2 elseif not b or c then r = 3 else r = 4 end
    assert(r == (a and 1 or (b and c) and 2 or (not b or c) and 3 or 4))
end

-- The right side is only evaluated when necessary, and in the same order.
local function order(expected)
    assert(log == expected, log)
    log = ""
end
if t("a") and f("b") and t("c") then assert(false) end order("ab")
if f("a") or t("b") or t("c") then else assert(false) end order("ab")
if not (f("a") and t("b")) and t("c") then else assert(false) end order("ac")
if (t("a") or t("b")) and not f("c") then else assert(false) end order("ac")
if f("a") and t("b") or f("c") and t("d") then assert(false) end order("ac")
local n = 0
while n < 3 and t(n) do n = n + 1 end order("012")
repeat n = n - 1 until n <= 0 or f(n) order("21")

-- Constants, also with NaN
local nan = 0 / 0
if nan < 1 or nan >= 1 or nan == nan then assert(false) end
if not (nan < 1) and not (nan >= 1) and nan ~= nan then else assert(false) end
if true and not false and not nil and 0 and "" then else assert(false) end
if false or nil then assert(false) end
if (false) then assert(false) end
while false do assert(false) end
while nil and t("x") do assert(false) end order("")
local count = 0
while true do count = count + 1 if count == 5 then break end end assert(count == 5)
while 1 do count = count + 1 if count >= 10 then goto done end end
::done:: assert(count == 10)
repeat count = count + 1 until true assert(count == 11)

-- Only the first value is used
local function none() end
local function two() return false, true end
if none() then assert(false) end
if two() then assert(false) end
if (two()) or none() then assert(false) end
local function variable(...) if ... then return 1 else return 2 end end
assert(variable() == 2 and variable(false, true) == 2 and variable(1) == 1)

-- The condition of a loop is compiled after its body, but does not see its variables. Every iteration has its own
-- variables, also when continuing or leaving the loop from inside of other blocks.
local x, closures = 0, {}
local function advance() x = x + 1 end
while x < 5 do
    local i = x
    advance()
    local x = i * 10
    closures[#closures + 1] = function() x = x + 1 return x end
    do
        local y = x
        closures[#closures + 1] = function() y = y + 100 return y end
        if i == 1 or i == 2 and y == 20 then goto continue end
        if i >= 3 and not (i > 3) then break end
    end
    x = x + 5
    ::continue::
end
assert(x == 4 and #closures == 8)
local results = {}
for i, closure in ipairs(closures) do closure() results[i] = closure() end
assert(table.concat(results, " ") == "7 200 12 210 22 220 32 230")

-- Closures in a condition
local calls = 0
while (function() calls = calls + 1 return calls < 4 end)() do end
assert(calls == 4)

-- Nested loops and conditions
local steps = 0
local i = 0
while i < 4 do
    local j = 0
    while j < 4 do
        if j > i then break elseif i == 2 then if j == 1 then j = 3 else steps = steps + 100 end else steps = steps + 1 end
        j = j + 1
    end
    i = i + 1
end
assert(steps == 1 + 2 + 100 + 4)
