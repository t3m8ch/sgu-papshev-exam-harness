== Закон Деметры
*Закон Деметры* (Law of Demeter), или _принцип минимальной информированности_, говорит о том, что объект должен взаимодействовать только со своими непосредственными «друзьями». Если объекту `A` нужны данные из внутреннего объекта `C`, которым владеет `B`, то `A` запрашивает нужные данные у `B`. Так `A` зависит от интерфейса `B`, а устройство `B` можно менять без правок в `A`.

По закону Деметры метод может вызывать операции:
- Самого объекта, которому принадлежит метод.
- Объектов, переданных ему в параметрах.
- Объектов, созданных внутри метода.
- Собственных компонентов объекта, например объектов, хранящихся в его полях.

Пример нарушения закона. Клиент сам получает термометр из станции и обращается к нему:
```python
class Thermometer:
    def get_temperature(self) -> float:
        return 21.5


class Station:
    def __init__(self) -> None:
        self._thermometer = Thermometer()

    def get_thermometer(self) -> Thermometer:
        return self._thermometer


def read_temperature(station: Station) -> float:
    return station.get_thermometer().get_temperature()


print(read_temperature(Station()))  # 21.5
```

Соблюдает закон. Клиент запрашивает температуру у станции, а она сама обращается к термометру:
```python

class Thermometer:
    def get_temperature(self) -> float:
        return 21.5


class Station:
    def __init__(self) -> None:
        self._thermometer = Thermometer()

    def get_temperature(self) -> float:
        return self._thermometer.get_temperature()


def read_temperature(station: Station) -> float:
    return station.get_temperature()


print(read_temperature(Station()))  # 21.5
```

== Диаграмма последовательности
#include "seq-diagram.typ"
