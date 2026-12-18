-- Weak tables and finalizers.

local function count(t)
    local n = 0
    for _ in pairs(t) do n = n + 1 end
    return n
end

local keep = { {}, function() end, coroutine.create(function() end) }

-- Weak values
local t = setmetatable({}, { __mode = "v" })
for i, v in ipairs(keep) do t[i] = v end
for i = 10, 20 do t[i] = {} end
t.a = {}
t.b = keep[1]
t.c = "a string " .. #keep
t.d = 5
t[{}] = 1
collectgarbage()
assert(t[1] == keep[1] and t[2] == keep[2] and t[3] == keep[3])
for i = 10, 20 do assert(t[i] == nil) end
assert(t.a == nil and t.b == keep[1] and t.c == "a string 3" and t.d == 5)
assert(count(t) == 7)

-- Weak keys
local t = setmetatable({}, { __mode = "k" })
for i, v in ipairs(keep) do t[v] = i end
for i = 1, 20 do t[{}] = i end
t["key " .. 1] = { "value" }
t[1] = { "array" }
t[1.5] = { "float" }
t[true] = { "boolean" }
collectgarbage()
for i, v in ipairs(keep) do assert(t[v] == i) end
assert(t["key 1"][1] == "value" and t[1][1] == "array" and t[1.5][1] == "float" and t[true][1] == "boolean")
assert(count(t) == 7)

-- Values that refer to their own key, and chains of keys in any order
local t = setmetatable({}, { __mode = "k" })
for i = 1, 10 do
    local k = {}
    t[k] = { k }
end
local first = {}
local k = first
for i = 1, 20 do
    local next = { i }
    t[k] = next
    k = next
end
k = nil
collectgarbage()
assert(count(t) == 20)
k = first
for i = 1, 20 do
    k = t[k]
    assert(k[1] == i)
end
first, k = nil, nil
collectgarbage()
assert(count(t) == 0)

-- Both
local t = setmetatable({}, { __mode = "kv" })
t[keep[1]] = {}
t[{}] = keep[1]
t[keep[2]] = keep[1]
t[1] = {}
collectgarbage()
assert(count(t) == 1 and t[keep[2]] == keep[1])

-- Adding the same number of entries again does not need more memory
local t = setmetatable({}, { __mode = "k" })
for round = 1, 20 do
    for i = 1, 100 do t[{}] = {} end
    collectgarbage()
    assert(next(t) == nil)
end

-- Not weak anymore
local mt = { __mode = "v" }
local t = setmetatable({}, mt)
t[1] = {}
setmetatable(t, nil)
collectgarbage()
assert(type(t[1]) == "table")

-- Finalizers are called in the reverse order
local log = {}
local mt = { __gc = function(o) log[#log + 1] = o.name end }
-- All of them have to become garbage at the same time
local objects = {}
for i = 1, 3 do objects[i] = setmetatable({ name = i }, mt) end
objects = nil
local alive = setmetatable({ name = "alive" }, mt)
collectgarbage()
assert(table.concat(log, " ") == "3 2 1")
collectgarbage()
assert(#log == 3)
assert(alive.name == "alive")

-- The field has to exist when the metatable is set
local late = {}
setmetatable({}, late)
late.__gc = function() error("not possible") end
collectgarbage()

-- Objects can be used by the finalizer, also if they are only reachable from there
local saved
do
    local o = setmetatable({ inner = { 1, 2, 3 } }, { __gc = function(o) saved = o end })
    o.self = o
end
collectgarbage()
assert(saved.inner[3] == 3 and saved.self == saved)
-- It is only called once, unless the metatable is set again
local previous = saved
saved = nil
previous = nil
collectgarbage()
assert(saved == nil)

-- Errors are ignored, and there can be new objects with finalizers
local calls = 0
setmetatable({}, { __gc = function() error("ignored") end })
local function create()
    setmetatable({}, { __gc = function() calls = calls + 1 if calls < 5 then create() end end })
end
create()
for i = 1, 6 do collectgarbage() end
assert(calls == 5)

-- They can also be called in between of any other instructions
local finalized = 0
local mt = { __gc = function() finalized = finalized + 1 end }
local sum = 0
for i = 1, 2000 do
    local o = setmetatable({ i }, mt)
    sum = sum + o[1] + select("#", table.unpack({ 1, 2, 3 }))
end
assert(sum == 2000 * 2001 // 2 + 6000)
collectgarbage()
assert(finalized >= 1999)

-- Weak values do not refer to finalized objects, weak keys do
local values = setmetatable({}, { __mode = "v" })
local keys = setmetatable({}, { __mode = "k" })
local seen
do
    local o = setmetatable({}, { __gc = function(o) seen = { values[1], keys[o] } end })
    values[1] = o
    keys[o] = "found"
end
collectgarbage()
assert(seen[1] == nil and seen[2] == "found")
