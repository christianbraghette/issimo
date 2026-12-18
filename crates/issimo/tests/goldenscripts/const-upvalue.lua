--- error
--- runtime error: compile error: compiler error at line 8: attempt to assign to const variable 'a'

local a <const> = 1
local function f()
    local b = a
    return function()
        a = b
    end
end
