--- error
--- runtime error: compile error: compiler error at line 7: attempt to assign to const variable 'a'

local a <const> = 5

local function b()
    function a()
    end
end
