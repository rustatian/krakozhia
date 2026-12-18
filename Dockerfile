FROM docker.io/oven/bun:1-slim AS web
WORKDIR /src/web

COPY web/package.json web/bun.lock ./
RUN bun install --frozen-lockfile

COPY web/ ./
RUN bun run build

FROM docker.io/library/golang:1.27-bookworm AS build
WORKDIR /src

COPY go.mod go.sum ./
RUN go mod download

COPY . .
COPY --from=web /src/web/dist ./web/dist
RUN CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags="-s -w" -o /out/krakozhia .

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /out/krakozhia /krakozhia
EXPOSE 8080
EXPOSE 9090
ENTRYPOINT ["/krakozhia"]
CMD ["serve"]
