# SPDX-License-Identifier: GPL-3.0-or-later
FROM python:3.11-slim
WORKDIR /app
COPY health.py .
USER 65534
CMD ["python", "health.py"]
