
do
    assert(1 << 1 == 2)
    assert(2147483647 << 0 == 2147483647)
    assert((1 << 31) - 1 == 2147483647)

    -- Shift right is logical (unsigned)
    assert(-1 >> 1 == 2147483647)
end

do
    -- Check overflow cases
    assert(1 << 32 == 0)
    assert(-1 >> 32 == 0)

    assert(1 << (1 << 30) == 0)
    assert(1 >> (1 << 30) == 0)
end

do
    assert(0 ~= 1 + 1)
end

-- Impl bugs caught by PUC-Rio Lua's test suite:
do
    local i, j = -16, 3
    assert(i // j == math.floor(i / j))
end
