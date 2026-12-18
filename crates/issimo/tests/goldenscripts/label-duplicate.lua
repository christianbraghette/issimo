--- error
--- runtime error: compile error: compiler error at line 8: label 'a' already defined on line 5

do
    ::a::
    local x = 1
    do
        ::a::
    end
end
