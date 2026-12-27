# metor notebook 1
# range: last 5m

# %% [markdown]
"""
# Tumble rate
How fast the made-up satellite turns, from `adcs.sensors`. Press **Shift+Enter** in a query to run it.
"""

# %% sql rates
"""
select time, gyro_b, temp from adcs.sensors
where time between $start and $end
order by time
"""

# %% panel plot from=rates
"""
"""

# %% sql warmest
"""
select date_trunc('minute', time) as minute, max(temp) as peak, count(*) as samples
from rates group by minute order by minute
"""

# %%
class Sensors(Frame):
    gyro_b: Vec3
    temp: f64


class Speed(Frame):
    value: f64


@system
def spin_rate(ctx: Ctx, *, sensors: Sensors) -> Speed:
    return Speed(value=norm(sensors.gyro_b))


# %% [markdown]
"""
`replay` steps a system over a query's rows, in the same code a vehicle runs. Its result is a name like a query's.
"""

# %%
speed = replay(spin_rate, sensors=rates)
plot(speed.time, speed.value, label="spin rate")

fastest = 0.0
for value in speed.value:
    if value > fastest:
        fastest = value
log.info("fastest", rate=fastest)
