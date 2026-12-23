-- A module for a sensor, which needs `i2c.read` from the firmware.
local bme280 = {}

local ADDRESS = 0x76

function bme280.temperature()
    local raw = i2c.read(ADDRESS, 0xfa)
    return raw / 100
end

return bme280
