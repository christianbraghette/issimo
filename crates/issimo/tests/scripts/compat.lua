-- The behavior of PUC-Rio Lua 5.4 with `LUA_32BITS`.

local function check(value, expected)
    if value ~= expected then
        error("expected " .. tostring(expected) .. ", got " .. tostring(value), 2)
    end
end

local function check_error(expected, f, ...)
    local ok, err = pcall(f, ...)
    check(ok, false)
    check(err, expected)
end

do -- numbers
    check(tostring(3.0), "3.0")
    check(tostring(-0.0), "-0.0")
    check(tostring(1e15), "1e+15")
    check(tostring(2 ^ 53), "9.007199e+15")
    check(tostring(0.1), "0.1")
    check(tostring(1 / 0), "inf")
    check(tostring(-1 / 0), "-inf")
    check(1.0 .. "", "1.0")
    check(math.type("10" + 1), "integer")
    check("10" + 1, 11)
    check(math.type("0x10" * "2"), "integer")
    check(math.type("10" + 1.0), "float")
    check(math.type(-"2"), "integer")
    check(math.type("10" / 2), "float")
    check("10" // "3", 3)
    check(1 << -1, 0)
    check(2 >> -1, 4)
    check(-1 >> 1, 0x7fffffff)
    check(1 << 32, 0)
    check("3" | 0, 3)
    check(5 % -math.huge, -math.huge)
    check(tonumber("inf"), nil)
    check(tonumber("nan"), nil)
    check(tonumber("", 10), nil)
    check(tonumber("  0x1p4  "), 16.0)
    check(tonumber("1e"), nil)
end

do -- strings have methods
    local s = "Hello"
    check(s:len(), 5)
    check(s:upper(), "HELLO")
    check(("x"):byte(), 120)
    check(s.missing, nil)
    check(getmetatable("").__index, string)
    string.twice = function(s) return s .. s end
    check(s:twice(), "HelloHello")
    string.twice = nil
    check(#s, 5)
end

do -- numeric for loops
    local function count(a, b, c)
        local n, last = 0, nil
        for i = a, b, c or 1 do
            n = n + 1
            last = i
            if n > 100 then break end
        end
        return n, last
    end
    local function check_loop(n, last, ...)
        local a, b = count(...)
        check(a, n)
        check(b, last)
        check(math.type(b), math.type(last))
    end
    check_loop(3, 3, 1, 3)
    check_loop(0, nil, 3, 1)
    check_loop(3, 3, 1, 3.9)
    check_loop(3, -3, -1, -3.9, -1)
    check_loop(3, math.mininteger + 2, math.mininteger, math.mininteger + 2)
    check_loop(3, math.maxinteger, math.maxinteger - 2, math.maxinteger)
    check_loop(3, math.maxinteger, math.maxinteger - 2, math.huge)
    check_loop(3, math.mininteger, math.mininteger + 2, -math.huge, -1)
    check_loop(0, nil, 1, -math.huge)
    check_loop(0, nil, 1, 0 / 0)
    check_loop(3, 2.0, 1.0, 2, 0.5)
    check_loop(3, math.maxinteger - 1, math.mininteger, math.maxinteger, math.maxinteger)
    check_loop(2, math.mininteger, 0, math.mininteger, math.mininteger)
    -- The loop does not use the variable itself
    local n = 0
    for i = 1, 3 do n = n + 1; i = 10 end
    check(n, 3)
end

do -- metatables
    local t = setmetatable({}, { __metatable = "locked" })
    check(getmetatable(t), "locked")
    local ok, err = pcall(setmetatable, t, {})
    check(ok, false)
    check(err, "cannot change a protected metatable")
    check(tostring(setmetatable({}, { __name = "Point" })):sub(1, 7), "Point: ")
    check(tostring({}):sub(1, 7), "table: ")
    check(tostring(print or tostring):sub(1, 10), "function: ")
    check_error("'__tostring' must return a string", tostring, setmetatable({}, { __tostring = function() return {} end }))
    local a = setmetatable({}, { __add = function(a, b) return "add" end, __unm = function(a, b) return rawequal(a, b) end })
    check("x" + a, "add")
    check(a + "x", "add")
    check(nil == false, false)
    check(-a, true)
    local keys = 0
    for k, v in pairs(setmetatable({}, { __pairs = function(t) return next, { 1, 2 }, nil end })) do keys = keys + 1 end
    check(keys, 2)
end

do -- errors
    local function message(source, ...)
        local f = assert(load(source, "=test"))
        local ok, err = pcall(f, ...)
        check(ok, false)
        check(type(err), "string")
        return err
    end
    check(message("local a = {}\nreturn a.b.c"), "test:2: attempt to index a nil value (field 'b')")
    check(message("return missing.x"), "test:1: attempt to index a nil value (global 'missing')")
    check(message("missing()"), "test:1: attempt to call a nil value (global 'missing')")
    check(message("local s = 'x' s:missing()"), "test:1: attempt to call a nil value (method 'missing')")
    check(message("local t = {} t.x.y = 1"), "test:1: attempt to index a nil value (field 'x')")
    check(message("local t = {} return t.a + 1"), "test:1: attempt to perform arithmetic on a nil value (field 'a')")
    check(message("local t = {} return 1 + t"):sub(1, 54), "test:1: attempt to perform arithmetic on a table value")
    check(message("local t = {} return 'a' .. t.a"), "test:1: attempt to concatenate a nil value (field 'a')")
    check(message("return {} < {}"), "test:1: attempt to compare two table values")
    check(message("return 1 < 'x'"), "test:1: attempt to compare number with string")
    check(message("return #5"), "test:1: attempt to get length of a number value")
    check(message("local a = 0 return 1 // a"), "test:1: attempt to divide by zero")
    check(message("local a = 0 return 1 % a"), "test:1: attempt to perform 'n%0'")
    check(message("local a = 1.5 return a | 1"), "test:1: number (local 'a') has no integer representation")
    check(message("local t = {} t[nil] = 1"), "test:1: table index is nil")
    check(message("local x, y = 1 return x + y"), "test:1: attempt to perform arithmetic on a nil value (local 'y')")
    check(message("local x local function f() return x.y end f()"), "test:1: attempt to index a nil value (upvalue 'x')")
    check(message("local x local function f() return x() end return (f())"), "test:1: attempt to call a nil value (upvalue 'x')")
    check(message("local t = setmetatable({}, { __index = 10 }) return t.x"), "test:1: attempt to index a number value")
    check(message("for i = 1, 'x' do end"), "test:1: bad 'for' limit (number expected, got string)")
    check(message("for i = 1, 2, 0 do end"), "test:1: 'for' step is zero")
    check(message("for k in 5 do end"), "test:1: attempt to call a number value (for iterator 'for iterator')")
    check(message("error('oops')"), "test:1: oops")
    check(message("error('oops', 0)"), "oops")
    check(message("local function f() error('oops', 2) end\nf()"), "test:2: oops")
    check(message("setmetatable(1)"), "test:1: bad argument #1 to 'setmetatable' (table expected, got number)")
    check(message("return string.len()"), "test:1: bad argument #1 to 'len' (string expected, got no value)")
    check(message("('x'):sub({})"), "test:1: bad argument #1 to 'sub' (number expected, got table)")
    check(message("return select(0)"), "test:1: bad argument #1 to 'select' (index out of range)")
    local t = {}
    local ok, err = pcall(error, t)
    check(err, t)
    ok, err = pcall(error)
    check(ok, false)
    check(err, nil)
    ok, err = pcall(5)
    check(err, "attempt to call a number value")
end

do -- xpcall
    local function handler(err) return "handled " .. err end
    local ok, a, b = xpcall(function(...) return ... end, handler, 1, 2)
    check(ok, true); check(a, 1); check(b, 2)
    ok, a = xpcall(error, handler, "x", 0)
    check(ok, false); check(a, "handled x")
    ok, a = xpcall(error, function() error("again", 0) end, "x", 0)
    check(ok, false); check(a, "again")
    ok, a = xpcall(5, handler)
    check(a, "handled attempt to call a number value")
end

do -- load
    check(load("return 1 + 1")(), 2)
    check(load("return ...")(5), 5)
    check(load("return x", "x", "t", { x = 7 })(), 7)
    local parts = { "return ", "4", "2" }
    local i = 0
    check(load(function() i = i + 1; return parts[i] end)(), 42)
    local f, err = load("x =", "=name")
    check(f, nil)
    check(err:sub(1, 7), "name:1:")
    f, err = load("\nx = = 1")
    check(err:sub(1, 18), '[string "..."]:2: ')
    f, err = load("return 1", "x", "b")
    check(f, nil)
    check(err, "attempt to load a text chunk (mode is 'b')")
    f, err = load(function() return {} end)
    check(err, "reader function must return a string")
    f, err = load(function() error("broken", 0) end)
    check(err, "broken")
end

do -- coroutines
    local gen = coroutine.wrap(function(a) local b = coroutine.yield(a + 1); return b * 2 end)
    check(gen(1), 2)
    check(gen(5), 10)
    local ok, err = pcall(gen)
    check(ok, false)
    check(err, "cannot resume dead coroutine")
    local co = coroutine.create(function() coroutine.yield() end)
    coroutine.resume(co)
    check(coroutine.close(co), true)
    check(coroutine.status(co), "dead")
    ok, err = coroutine.resume(co)
    check(ok, false)
    check(err, "cannot resume dead coroutine")
    ok, err = coroutine.resume(coroutine.running())
    check(err, "cannot resume non-suspended coroutine")
    local outer
    outer = coroutine.create(function()
        local inner = coroutine.create(function() return coroutine.status(outer) end)
        return select(2, coroutine.resume(inner))
    end)
    check(select(2, coroutine.resume(outer)), "normal")
    check(coroutine.wrap(function() return coroutine.isyieldable() end)(), true)
end

do -- other functions
    check(_G._G, _G)
    check(_VERSION, "Lua 5.4")
    check(rawequal("a", "a"), true)
    check(rawequal({}, {}), false)
    check(rawlen("abc"), 3)
    check(select("#", ipairs({})), 3)
    check(select("#", pairs({})), 3)
    check(collectgarbage(), 0)
    check(collectgarbage("step"), true)
    check(collectgarbage("isrunning"), true)
    check(math.type(collectgarbage("count")), "float")
    check(getmetatable(1), nil)
end

do -- callbacks in tail position
    local function f(t) return table.unpack(t) end
    local a, b, c = f({ 1, 2, 3 })
    check(a, 1); check(b, 2); check(c, 3)
    check((select("#", f({}))), 0)
    local function g() local x = 1; local function get() return x end; return pcall(get) end
    local ok, x = g()
    check(x, 1)
    local t = { f({ 1, 2 }), f({ 3, 4 }) }
    check(#t, 3)
end
