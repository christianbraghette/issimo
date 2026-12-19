-- The same as in algorithms.rs

local function fib_(n)
    if n < 2 then return n end
    return fib_(n - 1) + fib_(n - 2)
end
fib = fib_

function integers(n)
    local x, sum = 1, 0
    for i = 1, n do
        x = x * 1103515245 + 12345
        -- There is no arithmetic shift in Lua, this is the same.
        sum = (sum ~ (x // 65536)) + i
    end
    return sum
end

function floats(n)
    local inside = 0
    for py = 0, n - 1 do
        local y0 = py / n * 2.0 - 1.0
        for px = 0, n - 1 do
            local x0 = px / n * 3.0 - 2.0
            local x, y, i = 0.0, 0.0, 0
            while i < 50 and x * x + y * y <= 4.0 do
                local t = x * x - y * y + x0
                y = 2.0 * x * y + y0
                x = t
                i = i + 1
            end
            if i == 50 then inside = inside + 1 end
        end
    end
    return inside
end

function sieve(n)
    local size = 5000
    local flags, count = {}, 0
    for _ = 1, n do
        count = 0
        for i = 1, size do flags[i] = true end
        for i = 2, size do
            if flags[i] then
                count = count + 1
                for j = i * 2, size, i do flags[j] = false end
            end
        end
    end
    return count
end

local function sift(a, root, last)
    local value = a[root]
    while root * 2 <= last do
        local child = root * 2
        if child < last and a[child] < a[child + 1] then child = child + 1 end
        if a[child] <= value then break end
        a[root] = a[child]
        root = child
    end
    a[root] = value
end

function heapsort(n)
    local a, x = {}, 1
    for i = 1, n do
        x = x * 1103515245 + 12345
        a[i] = x // 65536
    end
    for i = n // 2, 1, -1 do sift(a, i, n) end
    for last = n, 2, -1 do
        a[1], a[last] = a[last], a[1]
        sift(a, 1, last - 1)
    end
    for i = 2, n do
        if a[i - 1] > a[i] then return -1 end
    end
    return a[n // 2]
end

function strings(n)
    local sum = 0
    for i = 1, n do
        local s = "item " .. i
        sum = sum + #s + s:byte(-1)
    end
    return sum
end

function host_calls(n)
    local host_add = host_add
    local sum = 0
    for i = 1, n do sum = host_add(sum, i) end
    return sum
end
