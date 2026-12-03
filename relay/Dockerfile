FROM node:22-alpine
WORKDIR /app
ENV NODE_ENV=production
COPY package.json package-lock.json ./
RUN npm ci --omit=dev && npm cache clean --force
# After npm ci so that changing it keeps the cached dependency layer (the server cannot reach npm).
ENV DATA_DIR=/app/data
COPY server.js ./
COPY public ./public
# Node registry (nodes.json); a named volume created here inherits this ownership.
RUN mkdir -p /app/data && chown node:node /app/data
USER node
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s CMD wget -qO- http://127.0.0.1:8080/healthz || exit 1
CMD ["node", "server.js"]
