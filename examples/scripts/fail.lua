local function read_sensor(sensor)
    return sensor.value * 2
end

local function update()
    warn("updating ", 2, " sensors")
    read_sensor({ value = 1 })
    read_sensor(nil)
end

update()
