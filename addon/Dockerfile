ARG BUILD_FROM
# The add-on copies its binary out of the standalone image, which CI publishes
# as latest before it builds the add-on
ARG GOVEE_IMAGE=ghcr.io/matrixjson/govee2mqtt:latest
FROM ${GOVEE_IMAGE} AS govee2mqtt
FROM $BUILD_FROM
COPY run.sh /run.sh
COPY --from=govee2mqtt /app/govee /app/
COPY --from=govee2mqtt /app/assets /app/assets/
COPY --from=govee2mqtt /app/AmazonRootCA1.pem /app/
CMD [ "/run.sh" ]
