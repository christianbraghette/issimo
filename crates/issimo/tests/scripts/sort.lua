
function is_sorted(list)
    for i = 2, #list do
        if list[i - 1] > list[i] then
            return false
        end
    end
    return true
end

do
    local t = { }
    table.sort(t)
    assert(#t == 0)

    t = { 4, 9, 3, 1 }
    table.sort(t)
    assert(#t == 4 and is_sorted(t))
end

do
    local list = {}
    for i = 1, 100 do
        table.insert(list, math.random())
    end

    table.sort(list)
    assert(#list == 100 and is_sorted(list))
end

-- Different orders and sizes, the result must have the same elements.
do
    local orders = {
        function(i) return i end,
        function(i, n) return n - i end,
        function() return 7 end,
        function(i) return i % 3 end,
        function(i, n) return i <= n // 2 and i or n - i end,
        function(i) return i * 7919 % 1009 end,
    }
    for _, order in ipairs(orders) do
        for _, n in ipairs({ 1, 2, 3, 4, 5, 10, 99, 101, 102, 1000 }) do
            for _, cmp in ipairs({ false, function(a, b) return a > b end }) do
                local list, counts = {}, {}
                for i = 1, n do
                    local value = order(i, n)
                    list[i] = value
                    counts[value] = (counts[value] or 0) + 1
                end
                table.sort(list, cmp or nil)
                assert(#list == n)
                for i, value in ipairs(list) do
                    counts[value] = counts[value] - 1
                    if i > 1 then
                        assert(not (cmp or function(a, b) return a < b end)(value, list[i - 1]))
                    end
                end
                for _, count in pairs(counts) do
                    assert(count == 0)
                end
            end
        end
    end
end

-- Metamethods of the table and of its elements
do
    local data = { 3, 1, 2, 5, 4 }
    local proxy = setmetatable({}, {
        __len = function() return #data end,
        __index = data,
        __newindex = function(_, k, v) data[k] = v end,
    })
    table.sort(proxy)
    assert(next(proxy) == nil and is_sorted(data))

    local mt = { __lt = function(a, b) return a.x < b.x end }
    local list = {}
    for i = 1, 20 do
        list[i] = setmetatable({ x = i * 7 % 20 }, mt)
    end
    table.sort(list)
    for i = 1, 20 do
        assert(list[i].x == i - 1)
    end
end

-- Yielding in the order function
do
    local list = { 5, 2, 4, 1, 3 }
    local co = coroutine.wrap(function()
        table.sort(list, function(a, b)
            coroutine.yield(true)
            return a < b
        end)
        return false
    end)
    while co() do end
    assert(is_sorted(list) and #list == 5)
end

-- Sorting does not change the state of math.random
do
    math.randomseed(42)
    local expected = math.random(1000000)
    math.randomseed(42)
    local list = {}
    for i = 1, 1000 do
        list[i] = i % 10
    end
    table.sort(list)
    assert(math.random(1000000) == expected)
end

-- Errors have the position of the caller, also from a nested call.
do
    local function check(message, list, cmp)
        local ok, err = pcall(function()
            table.sort(list, cmp)
        end)
        assert(not ok and err:find(message, 1, true), err)
        assert(not err:find("^sort.lua:%d+: .*sort.lua"), err)
        return err
    end

    local list = {}
    for i = 1, 100 do
        list[i] = i
    end
    local err = check("invalid order function for sorting", list, function() return true end)
    local line = err:match(":(%d+):")

    -- Only returns true in nested calls.
    local count = 0
    for i = 1, 100 do
        list[i] = i * 37 % 101
    end
    err = check("invalid order function for sorting", list, function(a, b)
        count = count + 1
        return count > 200 or a < b
    end)
    assert(err:match(":(%d+):") == line, err)

    err = check("bad argument #2 to 'sort' (function expected, got number)", { 2, 1 }, 1)
    assert(err:match(":(%d+):") == line, err)
end
