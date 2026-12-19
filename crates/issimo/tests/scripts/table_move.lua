
local function arrays_eq(a, b)
    for k, v in pairs(a) do
        if b[k] ~= v then return false end
    end
    for k, v in pairs(b) do
        if a[k] ~= v then return false end
    end
    return true
end

do
    local t = { 1, 2, 3 }
    table.move(t, 1, 3, 4)
    assert(arrays_eq(t, { 1, 2, 3, 1, 2, 3 }))

    t = { 1, 2, 3 }
    table.move(t, 1, 3, 1)
    assert(arrays_eq(t, { 1, 2, 3 }))

    table.move(t, 2, 3, 2)
    assert(arrays_eq(t, { 1, 2, 3 }))

    table.move(t, 2, 3, 1)
    assert(arrays_eq(t, { 2, 3, 3 }))

    table.move(t, 1, 1, 3)
    assert(arrays_eq(t, { 2, 3, 2 }))
end

do
    local t

    -- forward overlapping copy
    t = { 1, 2, 3, 4, 5 }
    table.move(t, 1, 5, 3)
    assert(arrays_eq(t, { 1, 2, 1, 2, 3, 4, 5 }))

    -- backward overlapping copy
    t = { 1, 2, 3, 4, 5 }
    table.move(t, 3, 5, 1)
    assert(arrays_eq(t, { 3, 4, 5, 4, 5 }))

    t = { 1, 2, 3, 4, 5 }
    table.move(t, 1, 5, 3, t) -- with explicit dest of self
    assert(arrays_eq(t, { 1, 2, 1, 2, 3, 4, 5 }))

    t = { 1, 2, 3, 4, 5 }
    table.move(t, 3, 5, 1, t) -- with explicit dest of self
    assert(arrays_eq(t, { 3, 4, 5, 4, 5 }))
end

do
    local a = { 1, 2, 3 }
    local b = {}

    table.move(a, 1, 3, 2, b)
    assert(arrays_eq(b, { nil, 1, 2, 3 }))
    assert(arrays_eq(a, { 1, 2, 3 }))

    b = {}
    table.move(a, 1, 3, -1, b)
    assert(arrays_eq(b, { [-1] = 1, [0] = 2, 3 }))
end

-- Types and limits of the arguments
do
    local max, min = math.maxinteger, math.mininteger
    assert(arrays_eq(table.move({ 1, 2 }, "1", 2.0, 2), { 1, 1, 2 }))
    assert(table.move({ [max] = 5 }, max, max, 1)[1] == 5)
    assert(table.move({ [min] = 5 }, min, min, 1)[1] == 5)
    assert(table.move({ 5 }, 1, 1, max)[max] == 5)
    assert(#table.move({}, 1, min + 0.0, 1) == 0)

    local function check(message, ...)
        local ok, err = pcall(function(...) table.move(...) end, ...)
        assert(not ok and err:find(message, 1, true), err)
    end
    for _, value in ipairs({ 1.5, 2147483648.0, -4294967296.0, math.huge, -math.huge, 0 / 0, "1.5" }) do
        check("bad argument #3 to 'move' (number", {}, 1, value, 1)
    end
    check("bad argument #2 to 'move' (number expected, got nil)", {})
    check("bad argument #4 to 'move' (number expected, got string)", {}, 1, 1, "x")
    check("bad argument #4 to 'move' (number expected, got table)", {}, 1, 1, {})
    check("too many elements to move", {}, min, 0, 1)
    check("destination wrap around", {}, 1, 2, max)
end
