-- Another app, which runs at the same time.
for i = 1, 2 do
    print("counter", i)
    coroutine.yield()
end
error("counter has failed")
