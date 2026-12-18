-- Variables with the attribute `<close>`.

local log
local function closer(name, err)
    return setmetatable({}, {
        __close = function(_, e)
            log[#log + 1] = name .. ":" .. tostring(e)
            if err then error(err, 0) end
        end,
    })
end

local function check(expected, f, ...)
    log = {}
    local results = table.pack(pcall(f, ...))
    local got = table.concat(log, " ")
    if got ~= expected then
        error("expected '" .. expected .. "', got '" .. got .. "'", 2)
    end
    return table.unpack(results, 1, results.n)
end

-- End of a block, in reverse order
check("b:nil a:nil end:nil", function()
    do
        local a <close> = closer("a")
        local b <close> = closer("b")
        local c <close> = nil
        local d <close> = false
    end
    log[#log + 1] = "end:nil"
end)

-- Return values are evaluated first, and are kept
local ok, a, b, c = check("x:nil", function()
    local v = 1
    local x <close> = closer("x")
    return v, (function() v = 2 return 5, 6 end)()
end)
assert(ok and a == 1 and b == 5 and c == 6)

-- Not a tail call
local ok, a, b = check("in x:nil", function()
    local x <close> = closer("x")
    local function f(...) log[#log + 1] = "in" return ... end
    return f(1, 2)
end)
assert(ok and a == 1 and b == 2)

-- Jumps
check("x:nil x:nil x:nil", function()
    for i = 1, 5 do
        local x <close> = closer("x")
        if i == 3 then break end
    end
end)
check("x:nil y:nil x:nil y:nil end", function()
    local i = 0
    ::again::
    do
        local y <close> = closer("y")
        local x <close> = closer("x")
        i = i + 1
        if i < 2 then goto again end
    end
    log[#log + 1] = "end"
end)
check("x:nil x:nil", function()
    local i = 0
    while true do
        local x <close> = closer("x")
        i = i + 1
        if i == 2 then return end
    end
end)
check("r:nil r:nil", function()
    local i = 0
    repeat
        local r <close> = closer("r")
        i = i + 1
    until i == 2 and r ~= nil
end)

-- Errors
local ok, err = check("b:oops a:oops", function()
    local a <close> = closer("a")
    local b <close> = closer("b")
    error("oops", 0)
end)
assert(not ok and err == "oops")
ok, err = check("c:oops b:oops a:second", function()
    local a <close> = closer("a")
    local b <close> = closer("b", "second")
    local c <close> = closer("c")
    error("oops", 0)
end)
assert(not ok and err == "second")
ok, err = check("b:nil a:late", function()
    local a <close> = closer("a")
    do
        local b <close> = closer("b", "late")
    end
end)
assert(not ok and err == "late")
ok, err = check("inner:deep outer:deep", function()
    local outer <close> = closer("outer")
    local function f()
        local inner <close> = closer("inner")
        error("deep", 0)
    end
    f()
end)
assert(not ok and err == "deep")

ok, err = pcall(load("local bad <close> = 5", "=test"))
assert(not ok and err == "test:1: variable 'bad' got a non-closable value")
ok, err = pcall(function()
    local x <close> = setmetatable({}, { __close = print or true })
    getmetatable(x).__close = nil
end)
assert(not ok)

-- The fourth value of a generic loop is closed
local function iterate(n)
    return function(_, i) if i < n then return i + 1 end end, nil, 0, closer("loop")
end
check("1 2 loop:nil", function()
    for i in iterate(2) do log[#log + 1] = tostring(i) end
end)
check("1 loop:nil", function()
    for i in iterate(2) do log[#log + 1] = tostring(i) break end
end)
check("loop:nil", function()
    for i in iterate(2) do return i end
end)
check("loop:stop", function()
    for i in iterate(2) do error("stop", 0) end
end)
-- Other ways to pass the values
local n = 0
for k, v in next, { 1, 2, 3 } do n = n + v end
assert(n == 6)
for i in (function(_, i) if not i then return 1 end end), nil do n = n + i end
assert(n == 7)
for i in (function(_, i) return false end), (function() return nil, 1 end)() do n = n + 1 break end
assert(n == 8)

-- Coroutines
check("x:nil", function()
    local co = coroutine.create(function()
        local x <close> = closer("x")
        coroutine.yield(1)
    end)
    coroutine.resume(co)
    assert(coroutine.close(co) == true)
    assert(coroutine.status(co) == "dead")
end)
ok, a, b = check("y:nil x:broken", function()
    local co = coroutine.create(function()
        local x <close> = closer("x")
        local y <close> = closer("y", "broken")
        coroutine.yield(1)
    end)
    coroutine.resume(co)
    return coroutine.close(co)
end)
assert(ok and a == false and b == "broken")
-- A metamethod can yield
local co = coroutine.wrap(function()
    local x <close> = setmetatable({}, { __close = function() coroutine.yield("closing") end })
    return "result"
end)
assert(co() == "closing")
assert(co() == "result")

-- Captured variables keep their value
local get
do
    local x <close> = setmetatable({ 7 }, { __close = function() end })
    get = function() return x[1] end
end
assert(get() == 7)
