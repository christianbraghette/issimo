do
    local f = nil

    local function f()
        return "yes"
    end

    
    assert(f() == "yes")
end

do
    local f = nil

    local function go()
        function f()
            return "yes"
        end
    end

    go()
    assert(f() == "yes")
end

do
    local x, y
    local function abc(a, b, c)
        x = b
        y = c
    end

    abc({})
    assert(x == nil and y == nil)
end

do
    local x, y
    local function test()
        local function abc(a, b, c)
            x = b
            y = c
        end
        return abc({})
    end

    test()
    assert(x == nil and y == nil)
end

-- Any number of arguments and results, also less and more than there are parameters and variables.
do
    for count = 0, 20 do
        local values = {}
        for i = 1, count do values[i] = i * 10 end
        local f = {
            [0] = function() return end,
            [1] = function(a) return a end,
            [3] = function(a, b, c) return c, b, a end,
            [8] = function(a, b, c, d, e, f, g, h) return h, g, f, e, d, c, b, a end,
            [9] = function(a, b, c, d, e, f, g, h, i) return i, h, g, f, e, d, c, b, a end,
            [12] = function(a, b, c, d, e, f, g, h, i, j, k, l) return l, k, j, i, h, g, f, e, d, c, b, a end,
        }
        if f[count] then
            local results = table.pack(f[count](table.unpack(values)))
            assert(results.n == count)
            for i = 1, count do assert(results[i] == values[count - i + 1]) end
        end
    end

    local function f12(a, b, c, d, e, f, g, h, i, j, k, l)
        local unused
        assert(unused == nil)
        return l, k, j, i, h, g, f, e, d, c, b, a
    end
    local before = "before"
    local a, b, c, d, e, f, g, h, i, j, k, l, m = f12(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)
    assert(a == 12 and b == 11 and c == 10 and d == 9 and e == 8 and f == 7)
    assert(g == 6 and h == 5 and i == 4 and j == 3 and k == 2 and l == 1 and m == nil)
    local a, b = f12(1, 2)
    assert(a == nil and b == nil)
    local a, b, c, d, e, f, g, h, i, j, k, l = f12(1, 2, 3)
    assert(a == nil and i == nil and j == 3 and k == 2 and l == 1)
    local a, b = f12(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)
    assert(a == 12 and b == 11 and before == "before")
end
