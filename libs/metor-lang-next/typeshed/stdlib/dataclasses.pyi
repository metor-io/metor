from typing import dataclass_transform

@dataclass_transform()
def dataclass[C](cls: C, /) -> C: ...
